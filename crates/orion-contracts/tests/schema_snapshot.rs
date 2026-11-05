use std::fs;

use std::collections::BTreeSet;

use orion_contracts::{
    ErrorEnvelope, HealthResponse, INVENTORY, ImageObjectKey, JwtClaims, LogManifest,
    LogManifestObjectKey, LogObjectKey, OPENAPI_V1_OPERATIONS, OPENAPI_V1_PROTECTED_OPERATIONS,
    RetryRequest, RetryResponse, SseEvent, TargetStatusItem, TargetStatusListResponse,
    TaskCreateRequest, TaskCreateResponse, TaskGetResponse, WsMessage, openapi_v1, snapshot_path,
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

const ADR_PATHS: &[&str] = &[
    "/v1/health",
    "/v1/tasks",
    "/v1/tasks/{task_id}",
    "/v1/tasks/{task_id}/retry",
    "/v1/attempts/{attempt_id}/logs",
    "/v1/attempts/{attempt_id}/targets",
    "/v1/workers",
];

fn openapi_snapshot() -> Value {
    let path = snapshot_path("openapi-orion-v1.json");
    let text =
        fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
    serde_json::from_str(&text).expect("openapi json")
}

fn required_header<'a>(operation: &'a Value, name: &str) -> Option<&'a Value> {
    operation["parameters"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|param| param["in"] == "header" && param["name"] == name)
        .filter(|param| param["required"] == Value::Bool(true))
}

#[test]
fn openapi_path_set_matches_adr() {
    let doc = openapi_snapshot();
    let paths: BTreeSet<&str> = doc["paths"]
        .as_object()
        .expect("paths")
        .keys()
        .map(String::as_str)
        .collect();
    let expected: BTreeSet<&str> = ADR_PATHS.iter().copied().collect();
    assert_eq!(paths, expected);

    let operations: BTreeSet<(&str, &str)> = doc["paths"]
        .as_object()
        .expect("paths")
        .iter()
        .flat_map(|(path, item)| {
            item.as_object()
                .expect("path item")
                .keys()
                .map(move |method| (path.as_str(), method.as_str()))
        })
        .collect();
    let expected: BTreeSet<(&str, &str)> = OPENAPI_V1_OPERATIONS.iter().copied().collect();
    assert_eq!(operations, expected);
}

#[test]
fn openapi_protected_operations_declare_401_and_request_id() {
    let doc = openapi_snapshot();
    let protected: BTreeSet<(&str, &str)> =
        OPENAPI_V1_PROTECTED_OPERATIONS.iter().copied().collect();
    for (path, method) in OPENAPI_V1_OPERATIONS {
        let operation = &doc["paths"][*path][*method];
        assert!(operation.is_object(), "{method} {path}");
        let is_protected = protected.contains(&(*path, *method));
        assert_eq!(
            operation["responses"].get("401").is_some(),
            is_protected,
            "401 on {method} {path}"
        );
        assert_eq!(
            required_header(operation, "X-Request-Id").is_some(),
            is_protected,
            "X-Request-Id on {method} {path}"
        );
    }
    assert!(!protected.contains(&("/v1/health", "get")));
    assert_eq!(protected.len(), OPENAPI_V1_OPERATIONS.len() - 1);
}

#[test]
fn openapi_bearer_security_scheme_covers_exactly_protected_operations() {
    let doc = openapi_snapshot();
    let scheme = &doc["components"]["securitySchemes"]["bearerAuth"];
    assert_eq!(scheme["type"], "http");
    assert_eq!(scheme["scheme"], "bearer");
    assert!(doc.get("security").is_none(), "no root-level security");

    let protected: BTreeSet<(&str, &str)> =
        OPENAPI_V1_PROTECTED_OPERATIONS.iter().copied().collect();
    for (path, method) in OPENAPI_V1_OPERATIONS {
        let operation = &doc["paths"][*path][*method];
        assert!(operation.is_object(), "{method} {path}");
        if protected.contains(&(*path, *method)) {
            assert_eq!(
                operation["security"],
                serde_json::json!([{ "bearerAuth": [] }]),
                "security on {method} {path}"
            );
        } else {
            assert!(
                operation.get("security").is_none(),
                "{method} {path} must not declare security"
            );
        }
    }
    assert_eq!(
        doc["paths"]["/v1/workers"]["get"]["security"],
        serde_json::json!([{ "bearerAuth": [] }])
    );
}

fn schema_ref(value: &Value) -> &str {
    value["content"]["application/json"]["schema"]["$ref"]
        .as_str()
        .expect("json $ref")
}

#[test]
fn openapi_operations_reference_adr_dtos() {
    let doc = openapi_snapshot();
    let paths = &doc["paths"];
    let ok = |path: &str, method: &str| &paths[path][method]["responses"]["200"];
    assert_eq!(
        schema_ref(ok("/v1/health", "get")),
        "#/components/schemas/HealthResponse"
    );
    assert_eq!(
        schema_ref(&paths["/v1/tasks"]["post"]["requestBody"]),
        "#/components/schemas/TaskCreateRequest"
    );
    assert_eq!(
        schema_ref(ok("/v1/tasks", "post")),
        "#/components/schemas/TaskCreateResponse"
    );
    assert_eq!(
        schema_ref(ok("/v1/tasks/{task_id}", "get")),
        "#/components/schemas/TaskGetResponse"
    );
    assert_eq!(
        schema_ref(&paths["/v1/tasks/{task_id}/retry"]["post"]["requestBody"]),
        "#/components/schemas/RetryRequest"
    );
    assert_eq!(
        schema_ref(ok("/v1/tasks/{task_id}/retry", "post")),
        "#/components/schemas/RetryResponse"
    );
    assert_eq!(
        schema_ref(ok("/v1/attempts/{attempt_id}/targets", "get")),
        "#/components/schemas/TargetStatusListResponse"
    );
    for name in [
        "HealthResponse",
        "TaskCreateRequest",
        "TaskCreateResponse",
        "TaskGetResponse",
        "RetryRequest",
        "RetryResponse",
        "TargetStatusListResponse",
        "TargetStatusItem",
    ] {
        assert!(
            doc["components"]["schemas"].get(name).is_some(),
            "component {name}"
        );
    }
}

fn error_statuses(operation: &Value) -> BTreeSet<String> {
    operation["responses"]
        .as_object()
        .expect("responses")
        .keys()
        .filter(|status| !status.starts_with('2') && !status.starts_with('1'))
        .cloned()
        .collect()
}

fn status_set(statuses: &[&str]) -> BTreeSet<String> {
    statuses.iter().map(|status| (*status).to_owned()).collect()
}

#[test]
fn openapi_error_status_sets_match_adr() {
    let doc = openapi_snapshot();
    let paths = &doc["paths"];
    let write = status_set(&["400", "401", "404", "409", "503"]);
    let read = status_set(&["400", "401", "404"]);
    assert_eq!(error_statuses(&paths["/v1/tasks"]["post"]), write);
    assert_eq!(error_statuses(&paths["/v1/tasks/{task_id}"]["get"]), read);
    assert_eq!(
        error_statuses(&paths["/v1/tasks/{task_id}/retry"]["post"]),
        write
    );
    assert_eq!(
        error_statuses(&paths["/v1/attempts/{attempt_id}/logs"]["get"]),
        read
    );
    assert_eq!(
        error_statuses(&paths["/v1/attempts/{attempt_id}/targets"]["get"]),
        read
    );
    for (path, method) in [
        ("/v1/tasks", "post"),
        ("/v1/tasks/{task_id}", "get"),
        ("/v1/tasks/{task_id}/retry", "post"),
        ("/v1/attempts/{attempt_id}/logs", "get"),
        ("/v1/attempts/{attempt_id}/targets", "get"),
    ] {
        for (status, response) in paths[path][method]["responses"]
            .as_object()
            .expect("responses")
        {
            if status.starts_with('4') || status.starts_with('5') {
                assert_eq!(
                    response["content"]["application/json"]["schema"]["$ref"],
                    "#/components/schemas/ErrorEnvelope",
                    "{method} {path} {status}"
                );
            }
        }
    }
}

#[test]
fn openapi_logs_stream_is_event_stream() {
    let doc = openapi_snapshot();
    let content =
        doc["paths"]["/v1/attempts/{attempt_id}/logs"]["get"]["responses"]["200"]["content"]
            .as_object()
            .expect("logs 200 content");
    let types: Vec<&str> = content.keys().map(String::as_str).collect();
    assert_eq!(types, vec!["text/event-stream"]);
}

#[test]
fn openapi_idempotency_key_is_required_only_on_create() {
    let doc = openapi_snapshot();
    for (path, method) in OPENAPI_V1_OPERATIONS {
        let operation = &doc["paths"][*path][*method];
        let on_create = *path == "/v1/tasks" && *method == "post";
        assert_eq!(
            required_header(operation, "Idempotency-Key").is_some(),
            on_create,
            "Idempotency-Key on {method} {path}"
        );
    }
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
