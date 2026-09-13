use std::fs;

use orion_contracts::{
    ErrorEnvelope, INVENTORY, ImageObjectKey, JwtClaims, LogManifest, LogManifestObjectKey,
    LogObjectKey, SseEvent, TaskCreateRequest, TaskCreateResponse, WsMessage, openapi_v1,
    snapshot_path,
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
