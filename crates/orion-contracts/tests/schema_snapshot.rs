use std::fs;

use std::collections::BTreeSet;

use orion_contracts::{
    ErrorEnvelope, HealthResponse, INVENTORY, ImageObjectKey, JwtClaims, LogManifest,
    LogManifestObjectKey, LogObjectKey, ReadyResponse, RetryRequest, RetryResponse, SseEvent,
    TargetStatusItem, TargetStatusListResponse, TaskCancelResponse, TaskCreateRequest,
    TaskCreateResponse, TaskGetResponse, TaskListResponse, TaskSourceRef, TaskSummaryItem,
    WorkerSessionItem, WorkerSessionListResponse, WsMessage, openapi_v1, snapshot_path,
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
        "schema.http.task-source-ref.json",
        schema_for::<TaskSourceRef>(),
    );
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
        "schema.http.ready-response.json",
        schema_for::<ReadyResponse>(),
    );
    assert_snapshot(
        "schema.http.task-get-response.json",
        schema_for::<TaskGetResponse>(),
    );
    assert_snapshot(
        "schema.http.task-summary-item.json",
        schema_for::<TaskSummaryItem>(),
    );
    assert_snapshot(
        "schema.http.task-list-response.json",
        schema_for::<TaskListResponse>(),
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
        "schema.http.task-cancel-response.json",
        schema_for::<TaskCancelResponse>(),
    );
    assert_snapshot(
        "schema.http.target-status-list-response.json",
        schema_for::<TargetStatusListResponse>(),
    );
    assert_snapshot(
        "schema.http.target-status-item.json",
        schema_for::<TargetStatusItem>(),
    );
    assert_snapshot(
        "schema.http.worker-session-item.json",
        schema_for::<WorkerSessionItem>(),
    );
    assert_snapshot(
        "schema.http.worker-session-list-response.json",
        schema_for::<WorkerSessionListResponse>(),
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
        "schema.http.ready-response.json",
        &["namespace", "status", "version"],
    );
    assert_fields(
        "schema.http.task-source-ref.json",
        &[
            "cl_link",
            "commit_sha",
            "head_revision",
            "ref_name",
            "repo_path",
        ],
    );
    let source_schema: Value = serde_json::from_str(
        &fs::read_to_string(snapshot_path("schema.http.task-source-ref.json"))
            .expect("read task-source-ref schema"),
    )
    .expect("parse task-source-ref schema");
    let props = source_schema["properties"]
        .as_object()
        .expect("task-source-ref properties");
    assert_eq!(props["repo_path"]["minLength"], 1);
    assert_eq!(props["repo_path"]["maxLength"], 512);
    assert_eq!(props["repo_path"]["pattern"], r"^/[A-Za-z0-9._/-]{0,511}$");
    assert_eq!(
        props["commit_sha"]["pattern"],
        r"^([0-9a-f]{40}|[0-9a-f]{64})$"
    );
    assert_eq!(props["cl_link"]["minLength"], 1);
    assert_eq!(props["cl_link"]["maxLength"], 128);
    assert_eq!(
        props["cl_link"]["pattern"],
        r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$"
    );
    assert_eq!(props["ref_name"]["minLength"], 1);
    assert_eq!(props["ref_name"]["maxLength"], 256);
    assert_eq!(props["ref_name"]["pattern"], r"^[^-\s\\][^\s\\]{0,255}$");
    assert_eq!(props["head_revision"]["minimum"].as_f64(), Some(1.0));
    assert_fields(
        "schema.http.task-get-response.json",
        &[
            "attempt_id",
            "created_at",
            "namespace",
            "operation",
            "source",
            "status",
            "targets",
            "task_id",
            "updated_at",
            "version",
        ],
    );
    assert_fields(
        "schema.http.task-summary-item.json",
        &[
            "attempt_id",
            "created_at",
            "matched_attempt_id",
            "namespace",
            "operation",
            "source",
            "status",
            "targets",
            "task_id",
            "updated_at",
            "version",
        ],
    );
    assert_fields(
        "schema.http.task-list-response.json",
        &["items", "namespace", "next_cursor", "version"],
    );
    assert_fields("schema.http.retry-request.json", &["namespace", "version"]);
    assert_fields(
        "schema.http.retry-response.json",
        &["attempt_id", "namespace", "status", "task_id", "version"],
    );
    assert_fields(
        "schema.http.task-cancel-response.json",
        &["attempt_id", "namespace", "status", "task_id", "version"],
    );
    let cancel_schema: Value = serde_json::from_str(
        &fs::read_to_string(snapshot_path("schema.http.task-cancel-response.json"))
            .expect("read task-cancel-response schema"),
    )
    .expect("parse task-cancel-response schema");
    let id_pattern = r"^[A-Za-z0-9](?:\.?[A-Za-z0-9_-])*\.?$";
    assert_eq!(
        cancel_schema["properties"]["namespace"]["pattern"],
        r"^orion\.v1$"
    );
    assert_eq!(
        cancel_schema["properties"]["version"]["minimum"].as_f64(),
        Some(1.0)
    );
    assert_eq!(
        cancel_schema["properties"]["version"]["maximum"].as_f64(),
        Some(1.0)
    );
    assert_eq!(cancel_schema["properties"]["task_id"]["minLength"], 1);
    assert_eq!(cancel_schema["properties"]["task_id"]["maxLength"], 128);
    assert_eq!(
        cancel_schema["properties"]["task_id"]["pattern"],
        id_pattern
    );
    assert_eq!(cancel_schema["properties"]["attempt_id"]["minLength"], 1);
    assert_eq!(cancel_schema["properties"]["attempt_id"]["maxLength"], 128);
    assert_eq!(
        cancel_schema["properties"]["attempt_id"]["pattern"],
        id_pattern
    );
    assert_eq!(
        cancel_schema["properties"]["status"]["pattern"],
        r"^cancelled$"
    );

    let ws_schema: Value = serde_json::from_str(
        &fs::read_to_string(snapshot_path("schema.ws-message.json"))
            .expect("read ws-message schema"),
    )
    .expect("parse ws-message schema");
    let cancel_variant = ws_schema["oneOf"]
        .as_array()
        .expect("ws oneOf")
        .iter()
        .find(|v| v["properties"]["type"]["enum"] == serde_json::json!(["cancel"]))
        .expect("ws cancel variant");
    assert_eq!(
        cancel_variant["properties"]["namespace"]["pattern"],
        r"^orion\.v1$"
    );
    assert_eq!(
        cancel_variant["properties"]["version"]["minimum"].as_f64(),
        Some(1.0)
    );
    assert_eq!(
        cancel_variant["properties"]["version"]["maximum"].as_f64(),
        Some(1.0)
    );
    for field in ["worker_id", "task_id", "attempt_id", "lease_id"] {
        assert_eq!(cancel_variant["properties"][field]["minLength"], 1);
        assert_eq!(cancel_variant["properties"][field]["maxLength"], 128);
        assert_eq!(cancel_variant["properties"][field]["pattern"], id_pattern);
    }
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
    assert_fields(
        "schema.http.worker-session-item.json",
        &[
            "connected",
            "connected_at",
            "hostname",
            "last_seen_at",
            "namespace",
            "session_id",
            "status",
            "version",
            "worker_id",
        ],
    );
    assert_fields(
        "schema.http.worker-session-list-response.json",
        &["items", "namespace", "next_cursor", "version"],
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
fn openapi_http_contract_matches_adr() {
    let document = openapi_v1();
    let paths = document["paths"].as_object().expect("paths object");
    let actual: BTreeSet<&str> = paths.keys().map(String::as_str).collect();
    let expected: BTreeSet<&str> = [
        "/v1/health",
        "/v1/ready",
        "/v1/tasks",
        "/v1/tasks/{task_id}",
        "/v1/tasks/{task_id}/retry",
        "/v1/tasks/{task_id}/cancel",
        "/v1/attempts/{attempt_id}/logs",
        "/v1/attempts/{attempt_id}/targets",
        "/v1/workers",
        "/v1/workers/status",
    ]
    .into_iter()
    .collect();
    assert_eq!(actual, expected);

    let protected = [
        ("/v1/tasks", "get"),
        ("/v1/tasks", "post"),
        ("/v1/tasks/{task_id}", "get"),
        ("/v1/tasks/{task_id}/retry", "post"),
        ("/v1/tasks/{task_id}/cancel", "post"),
        ("/v1/attempts/{attempt_id}/logs", "get"),
        ("/v1/attempts/{attempt_id}/targets", "get"),
        ("/v1/workers", "get"),
        ("/v1/workers/status", "get"),
    ];
    for (path, method) in protected {
        let operation = &document["paths"][path][method];
        assert!(operation["responses"].get("401").is_some(), "{path} 401");
        assert!(
            operation["parameters"]
                .as_array()
                .expect("parameters")
                .iter()
                .any(|parameter| parameter["name"] == "X-Request-Id"
                    && parameter["in"] == "header"
                    && parameter["required"] == true),
            "{path} X-Request-Id"
        );
    }

    assert!(
        document["paths"]["/v1/tasks"]["post"]["parameters"]
            .as_array()
            .expect("create parameters")
            .iter()
            .any(|parameter| parameter["name"] == "Idempotency-Key"
                && parameter["in"] == "header"
                && parameter["required"] == true)
    );
    assert!(
        document["paths"]["/v1/attempts/{attempt_id}/logs"]["get"]["responses"]["200"]["content"]
            .as_object()
            .expect("log content")
            .contains_key("text/event-stream")
    );
}

#[test]
fn openapi_success_dto_references_match_adr() {
    let document = openapi_v1();
    let cases = [
        (
            &document["paths"]["/v1/health"]["get"]["responses"]["200"],
            "HealthResponse",
        ),
        (
            &document["paths"]["/v1/ready"]["get"]["responses"]["200"],
            "ReadyResponse",
        ),
        (
            &document["paths"]["/v1/tasks"]["get"]["responses"]["200"],
            "TaskListResponse",
        ),
        (
            &document["paths"]["/v1/tasks"]["post"]["requestBody"],
            "TaskCreateRequest",
        ),
        (
            &document["paths"]["/v1/tasks"]["post"]["responses"]["200"],
            "TaskCreateResponse",
        ),
        (
            &document["paths"]["/v1/tasks/{task_id}"]["get"]["responses"]["200"],
            "TaskGetResponse",
        ),
        (
            &document["paths"]["/v1/tasks/{task_id}/retry"]["post"]["requestBody"],
            "RetryRequest",
        ),
        (
            &document["paths"]["/v1/tasks/{task_id}/retry"]["post"]["responses"]["200"],
            "RetryResponse",
        ),
        (
            &document["paths"]["/v1/tasks/{task_id}/cancel"]["post"]["responses"]["200"],
            "TaskCancelResponse",
        ),
        (
            &document["paths"]["/v1/attempts/{attempt_id}/targets"]["get"]["responses"]["200"],
            "TargetStatusListResponse",
        ),
        (
            &document["paths"]["/v1/workers/status"]["get"]["responses"]["200"],
            "WorkerSessionListResponse",
        ),
    ];
    for (container, name) in cases {
        let expected = format!("#/components/schemas/{name}");
        assert_eq!(
            container["content"]["application/json"]["schema"]["$ref"],
            expected
        );
        assert!(document["components"]["schemas"].get(name).is_some());
    }
    let list = &document["components"]["schemas"]["TargetStatusListResponse"];
    assert_eq!(
        list["properties"]["items"]["items"]["$ref"],
        "#/components/schemas/TargetStatusItem"
    );
    assert!(list.get("items").is_none());
    assert!(list.get("definitions").is_none());
    assert!(
        document["components"]["schemas"]
            .get("TargetStatusItem")
            .is_some()
    );
    let task_list = &document["components"]["schemas"]["TaskListResponse"];
    assert_eq!(
        task_list["properties"]["items"]["items"]["$ref"],
        "#/components/schemas/TaskSummaryItem"
    );
    assert!(task_list.get("definitions").is_none());
    assert!(
        document["components"]["schemas"]
            .get("TaskSummaryItem")
            .is_some()
    );
    let worker_list = &document["components"]["schemas"]["WorkerSessionListResponse"];
    assert_eq!(
        worker_list["properties"]["items"]["items"]["$ref"],
        "#/components/schemas/WorkerSessionItem"
    );
    assert!(worker_list.get("definitions").is_none());
    assert!(
        document["components"]["schemas"]
            .get("WorkerSessionItem")
            .is_some()
    );
}

#[test]
fn openapi_security_matches_adr() {
    let document = openapi_v1();
    let scheme = &document["components"]["securitySchemes"]["bearerAuth"];
    assert_eq!(scheme["type"], "http");
    assert_eq!(scheme["scheme"], "bearer");
    assert_eq!(scheme["bearerFormat"], "JWT");

    let protected = [
        ("/v1/tasks", "get"),
        ("/v1/tasks", "post"),
        ("/v1/tasks/{task_id}", "get"),
        ("/v1/tasks/{task_id}/retry", "post"),
        ("/v1/tasks/{task_id}/cancel", "post"),
        ("/v1/attempts/{attempt_id}/logs", "get"),
        ("/v1/attempts/{attempt_id}/targets", "get"),
        ("/v1/workers", "get"),
        ("/v1/workers/status", "get"),
    ];
    for (path, method) in protected {
        assert_eq!(
            document["paths"][path][method]["security"],
            serde_json::json!([{ "bearerAuth": [] }]),
            "{path} security"
        );
    }
    assert!(
        document["paths"]["/v1/health"]["get"]
            .get("security")
            .is_none()
    );
    assert!(
        document["paths"]["/v1/ready"]["get"]
            .get("security")
            .is_none()
    );
}

#[test]
fn openapi_error_status_sets_match_adr() {
    let document = openapi_v1();
    let cases: [(&str, &str, &[&str]); 10] = [
        ("/v1/health", "get", &[]),
        ("/v1/ready", "get", &["503"]),
        ("/v1/tasks", "get", &["400", "401"]),
        ("/v1/tasks", "post", &["400", "401", "404", "409", "503"]),
        ("/v1/tasks/{task_id}", "get", &["400", "401", "404"]),
        (
            "/v1/tasks/{task_id}/retry",
            "post",
            &["400", "401", "404", "409", "503"],
        ),
        (
            "/v1/tasks/{task_id}/cancel",
            "post",
            &["400", "401", "404", "409"],
        ),
        (
            "/v1/attempts/{attempt_id}/logs",
            "get",
            &["400", "401", "404"],
        ),
        (
            "/v1/attempts/{attempt_id}/targets",
            "get",
            &["400", "401", "404"],
        ),
        ("/v1/workers/status", "get", &["400", "401"]),
    ];
    for (path, method, expected) in cases {
        let responses = document["paths"][path][method]["responses"]
            .as_object()
            .expect("responses object");
        let actual: BTreeSet<&str> = responses
            .keys()
            .map(String::as_str)
            .filter(|status| *status != "200")
            .collect();
        let expected: BTreeSet<&str> = expected.iter().copied().collect();
        assert_eq!(actual, expected, "{path} {method}");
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
