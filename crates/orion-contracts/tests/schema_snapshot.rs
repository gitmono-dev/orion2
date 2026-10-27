use std::fs;

use std::collections::BTreeSet;

use orion_contracts::{
    ErrorEnvelope, HealthResponse, INVENTORY, ImageObjectKey, JwtClaims, LogManifest,
    LogManifestObjectKey, LogObjectKey, RetryRequest, RetryResponse, SseEvent, TargetStatusItem,
    TargetStatusListResponse, TaskCreateRequest, TaskCreateResponse, TaskGetResponse, WsMessage,
    openapi_v1, snapshot_path,
};
use serde_json::Value;

fn schema_for<T: schemars::JsonSchema>() -> Value {
    serde_json::to_value(schemars::schema_for!(T)).expect("schema json")
}

fn pretty(value: &Value) -> String {
    let mut encoded = serde_json::to_string_pretty(value).expect("pretty json");
    if !encoded.ends_with('\n') {
        encoded.push('\n');
    }
    encoded
}

fn assert_snapshot(name: &str, value: Value) {
    let path = snapshot_path(name);
    if std::env::var_os("ORION_UPDATE_SNAPSHOTS").is_some() {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create snapshots dir");
        }
        fs::write(&path, pretty(&value)).expect("write snapshot");
        return;
    }
    let expected = fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("missing snapshot {}: {err}", path.display()));
    assert_eq!(expected, pretty(&value), "snapshot mismatch for {name}");
}

#[test]
fn json_schema_snapshots_match_generated_types() {
    assert_snapshot(
        "schema.http.task-create-request.json",
        schema_for::<TaskCreateRequest>(),
    );
    assert_snapshot(
        "schema.http.task-create-response.json",
        schema_for::<TaskCreateResponse>(),
    );
    assert_snapshot(
        "schema.http.health-response.json",
        schema_for::<HealthResponse>(),
    );
    assert_snapshot(
        "schema.http.task-get-response.json",
        schema_for::<TaskGetResponse>(),
    );
    assert_snapshot(
        "schema.http.retry-request.json",
        schema_for::<RetryRequest>(),
    );
    assert_snapshot(
        "schema.http.retry-response.json",
        schema_for::<RetryResponse>(),
    );
    assert_snapshot(
        "schema.http.target-status-list-response.json",
        schema_for::<TargetStatusListResponse>(),
    );
    assert_snapshot(
        "schema.http.target-status-item.json",
        schema_for::<TargetStatusItem>(),
    );
    assert_snapshot("schema.error-envelope.json", schema_for::<ErrorEnvelope>());
    assert_snapshot("schema.ws-message.json", schema_for::<WsMessage>());
    assert_snapshot("schema.sse-event.json", schema_for::<SseEvent>());
    assert_snapshot("schema.jwt-claims.json", schema_for::<JwtClaims>());
    assert_snapshot("schema.object-key.json", schema_for::<LogObjectKey>());
    assert_snapshot(
        "schema.log-manifest-object-key.json",
        schema_for::<LogManifestObjectKey>(),
    );
    assert_snapshot("schema.log-manifest.json", schema_for::<LogManifest>());
    assert_snapshot(
        "schema.image-object-key.json",
        schema_for::<ImageObjectKey>(),
    );
    assert_snapshot("openapi-orion-v1.json", openapi_v1());
}

#[test]
fn http_dto_schema_field_sets_match_adr() {
    assert_fields(
        "schema.http.health-response.json",
        &["namespace", "status", "version"],
    );
    assert_fields(
        "schema.http.task-get-response.json",
        &[
            "attempt_id",
            "created_at",
            "namespace",
            "status",
            "targets",
            "task_id",
            "updated_at",
            "version",
        ],
    );
    assert_fields("schema.http.retry-request.json", &["namespace", "version"]);
    assert_fields(
        "schema.http.retry-response.json",
        &["attempt_id", "namespace", "status", "task_id", "version"],
    );
    assert_fields(
        "schema.http.target-status-list-response.json",
        &["items", "namespace", "next_cursor", "version"],
    );
    assert_fields(
        "schema.http.target-status-item.json",
        &[
            "action",
            "attempt_id",
            "category",
            "created_at",
            "identifier",
            "namespace",
            "status",
            "status_id",
            "target_configuration",
            "target_name",
            "target_package",
            "target_path",
            "task_id",
            "updated_at",
            "version",
        ],
    );
}

fn assert_fields(name: &str, expected: &[&str]) {
    let path = snapshot_path(name);
    let text =
        fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
    let value: Value = serde_json::from_str(&text).expect("snapshot json");
    let fields: BTreeSet<&str> = value["properties"]
        .as_object()
        .expect("properties")
        .keys()
        .map(String::as_str)
        .collect();
    let expected: BTreeSet<&str> = expected.iter().copied().collect();
    assert_eq!(fields, expected, "{name}");
}

#[test]
fn inventory_snapshot_paths_are_present() {
    for item in INVENTORY {
        let path = snapshot_path(item.snapshot);
        assert!(
            path.is_file() || std::env::var_os("ORION_UPDATE_SNAPSHOTS").is_some(),
            "missing snapshot {} for {}",
            path.display(),
            item.id
        );
    }
}
