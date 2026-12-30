#[path = "support/mod.rs"]
mod support;

use orion_contracts::{
    ErrorEnvelope, INVENTORY, ImageObjectKey, JwtClaims, LogManifest, LogManifestObjectKey,
    LogObjectKey, ReadyResponse, SERVER_HTTP_JWT_POLICY, SERVER_RUNNER_JWT_POLICY, TEST_JWT_POLICY,
    TaskCancelResponse, TaskCreateRequest, TaskCreateResponse, TaskGetResponse, TaskListResponse,
    TaskSourceRef, TaskSummaryItem, WorkerSessionItem, WorkerSessionListResponse, WsMessage,
    decode_sse_event, decode_ws_message, encode_sse_event, parse_resume_cursor,
};
use serde_json::Value;

use support::{fixture_json, fixture_value, read_fixture};

#[test]
fn inventory_success_fixtures_roundtrip() {
    for item in INVENTORY {
        assert_eq!(item.owner, "orion-contracts");
        assert_eq!(item.version, 1);
        let raw = read_fixture(item.success_fixture);
        assert!(!raw.is_empty(), "{} missing success fixture", item.id);
        match item.id {
            "http.post.v1.tasks" => {
                let request: TaskCreateRequest = fixture_value(item.success_fixture);
                request.validate().expect("task request");
                let encoded = serde_json::to_value(&request).expect("encode");
                let decoded: TaskCreateRequest =
                    serde_json::from_value(encoded).expect("roundtrip");
                decoded.validate().expect("roundtrip validate");
            }
            "http.get.v1.ready" => {
                for (fixture, status) in [
                    (item.success_fixture, "ready"),
                    (item.rejection_fixture, "unavailable"),
                ] {
                    let response: ReadyResponse = fixture_value(fixture);
                    response.validate().expect("readiness response");
                    assert_eq!(response.status, status);
                    let encoded = serde_json::to_value(&response).expect("encode");
                    let decoded: ReadyResponse =
                        serde_json::from_value(encoded).expect("roundtrip");
                    decoded.validate().expect("roundtrip validate");
                }
            }
            "error.envelope" => {
                let envelope: ErrorEnvelope = fixture_value(item.success_fixture);
                envelope.validate().expect("error envelope");
            }
            "error.conflict" | "error.not_found" | "error.stale_lease" | "error.unavailable" => {
                let envelope: ErrorEnvelope = fixture_value(item.success_fixture);
                envelope.validate().expect(item.id);
                assert_eq!(
                    envelope.code(),
                    match item.id {
                        "error.conflict" => ErrorEnvelope::CONFLICT,
                        "error.not_found" => ErrorEnvelope::NOT_FOUND,
                        "error.stale_lease" => ErrorEnvelope::STALE_LEASE,
                        "error.unavailable" => ErrorEnvelope::UNAVAILABLE,
                        other => panic!("unhandled error inventory id {other}"),
                    }
                );
            }
            id if id.starts_with("ws.") => {
                let value = fixture_json(item.success_fixture);
                decode_ws_message(&value).expect(id);
            }
            "sse.encode" => {
                let value = fixture_json(item.success_fixture);
                let event = decode_sse_event(&value).expect("encode source event");
                let frame = encode_sse_event(&event);
                assert!(frame.contains("id: 1\n"), "{frame}");
                assert!(frame.contains("event: log.chunk\n"), "{frame}");
                assert!(frame.contains("data: {"), "{frame}");
                assert!(frame.ends_with("\n\n"), "{frame}");
            }
            id if id.starts_with("sse.") => {
                let value = fixture_json(item.success_fixture);
                decode_sse_event(&value).expect(id);
            }
            "jwt.claims" => {
                let claims: JwtClaims = fixture_value(item.success_fixture);
                claims
                    .validate(1_700_000_000, &TEST_JWT_POLICY)
                    .expect("jwt success");
            }
            "jwt.server_http" => {
                let claims: JwtClaims = fixture_value(item.success_fixture);
                claims
                    .validate(1_700_000_000, &SERVER_HTTP_JWT_POLICY)
                    .expect("server HTTP jwt");
            }
            "jwt.server_runner" => {
                let claims: JwtClaims = fixture_value(item.success_fixture);
                claims
                    .validate(1_700_000_000, &SERVER_RUNNER_JWT_POLICY)
                    .expect("server runner jwt");
            }
            "object_key.log" => {
                let value = fixture_json(item.success_fixture);
                let key = value["key"].as_str().expect("key");
                let parsed = LogObjectKey::parse(key).expect("object key");
                assert_eq!(parsed.to_key(), key);
            }
            "object_key.log.manifest" => {
                let value = fixture_json(item.success_fixture);
                let key = value["key"].as_str().expect("key");
                let parsed = LogManifestObjectKey::parse(key).expect("manifest object key");
                assert_eq!(parsed.to_key(), key);
            }
            "log.manifest" => {
                let manifest: LogManifest = fixture_value(item.success_fixture);
                manifest.validate().expect("log.manifest");
                assert_eq!(manifest.last_sequence, 1);
                assert!(
                    !serde_json::to_value(&manifest)
                        .expect("manifest json")
                        .as_object()
                        .expect("object")
                        .contains_key("keys"),
                    "manifest must not embed a chunk key list"
                );
            }
            "object_key.image" => {
                let value = fixture_json(item.success_fixture);
                let key = value["key"].as_str().expect("key");
                let parsed = ImageObjectKey::parse(key).expect("image object key");
                assert_eq!(parsed.to_key(), key);
                assert_eq!(parsed.digest(), format!("sha256:{}", parsed.digest_hex));
            }
            other => panic!("unhandled inventory id {other}"),
        }
    }
}

#[test]
fn inventory_rejection_fixtures_exist() {
    for item in INVENTORY {
        let raw = read_fixture(item.rejection_fixture);
        assert!(!raw.is_empty(), "{} missing rejection fixture", item.id);
    }
}

#[test]
fn http_task_response_example_validates() {
    let response = TaskCreateResponse::accepted("task01", "att01");
    response.validate().expect("accepted response");
}

#[test]
fn sse_resume_success_cursor_parses() {
    let value: Value = fixture_json("sse/resume.success.json");
    let cursor = value["cursor"].as_str().expect("cursor");
    assert_eq!(parse_resume_cursor(cursor).expect("resume"), 3);
}

#[test]
fn task_source_ref_roundtrips_and_omits_source_key_when_none() {
    // 1. Legacy fixtures without `source` remain 100% compatible and omit `"source"` on serialize.
    let create_none: TaskCreateRequest = fixture_value("http/task.create.success.json");
    create_none.validate().expect("create without source");
    assert!(create_none.source.is_none());
    let create_none_val = serde_json::to_value(&create_none).expect("encode create none");
    assert!(
        !create_none_val
            .as_object()
            .expect("obj")
            .contains_key("source"),
        "source=None must omit 'source' key in TaskCreateRequest"
    );

    let ws_none_val = fixture_json("ws/task.success.json");
    let ws_none = decode_ws_message(&ws_none_val).expect("ws task without source");
    assert!(matches!(ws_none, WsMessage::Task { source: None, .. }));
    let ws_none_enc = serde_json::to_value(&ws_none).expect("encode ws task none");
    assert!(
        !ws_none_enc.as_object().expect("obj").contains_key("source"),
        "source=None must omit 'source' key in WsMessage::Task"
    );

    let get_none = TaskGetResponse {
        operation: Default::default(),
        namespace: "orion.v1".to_owned(),
        version: 1,
        task_id: "task01".to_owned(),
        attempt_id: "att01".to_owned(),
        status: "accepted".to_owned(),
        targets: vec!["//app:server".to_owned()],
        source: None,
        created_at: "2026-11-21T00:00:00Z".to_owned(),
        updated_at: "2026-11-21T00:00:01Z".to_owned(),
    };
    get_none.validate().expect("get without source");
    let get_none_val = serde_json::to_value(&get_none).expect("encode get none");
    assert!(
        !get_none_val
            .as_object()
            .expect("obj")
            .contains_key("source"),
        "source=None must omit 'source' key in TaskGetResponse"
    );

    // 2. Positive fixtures with `source = Some(...)` validate and roundtrip cleanly.
    let create_some: TaskCreateRequest = fixture_value("http/task.create.with-source.success.json");
    create_some.validate().expect("create with source");
    let src = create_some.source.as_ref().expect("source present");
    assert_eq!(src.repo_path, "/project/orion2");
    assert_eq!(src.commit_sha.len(), 40);
    assert_eq!(src.cl_link.as_deref(), Some("cl01"));
    assert_eq!(src.ref_name.as_deref(), Some("refs/heads/main"));
    assert_eq!(src.head_revision, Some(1));

    // Non-CL TaskSourceRef omits `head_revision` on serialization (100% backward compatible).
    let non_cl = TaskSourceRef {
        repo_path: "/project/orion2".to_owned(),
        commit_sha: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        cl_link: None,
        ref_name: Some("refs/heads/main".to_owned()),
        head_revision: None,
    };
    non_cl.validate().expect("non-CL source validates");
    let non_cl_val = serde_json::to_value(&non_cl).expect("encode non-cl");
    assert!(
        !non_cl_val
            .as_object()
            .expect("obj")
            .contains_key("head_revision"),
        "head_revision=None must omit key on serialization"
    );

    let get_some: TaskGetResponse = fixture_value("http/task.get.with-source.success.json");
    get_some.validate().expect("get with source (64-char sha)");
    assert_eq!(get_some.source.as_ref().expect("src").commit_sha.len(), 64);

    let ws_some_val = fixture_json("ws/task.with-source.success.json");
    let ws_some = decode_ws_message(&ws_some_val).expect("ws task with source");
    assert!(matches!(
        ws_some,
        WsMessage::Task {
            source: Some(_),
            ..
        }
    ));

    // 3. Upgraded historical v3 CL rows (`cl_link: Some, head_revision: None`) remain valid for
    //    GET/list responses and WS dispatch (`validate_read`), while `TaskCreateRequest::validate`
    //    strictly rejects them on new submissions.
    let legacy_v3_cl = TaskSourceRef {
        repo_path: "/project/orion2".to_owned(),
        commit_sha: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        cl_link: Some("cl-v3-legacy".to_owned()),
        ref_name: Some("refs/cl/cl-v3-legacy".to_owned()),
        head_revision: None,
    };
    assert_eq!(
        legacy_v3_cl
            .validate()
            .expect_err("strict validate rejects missing head_revision")
            .code(),
        ErrorEnvelope::INVALID_REQUEST
    );
    legacy_v3_cl
        .validate_read()
        .expect("read/dispatch validate allows upgraded v3 CL row");
    let legacy_get = TaskGetResponse {
        operation: Default::default(),
        namespace: "orion.v1".to_owned(),
        version: 1,
        task_id: "task01".to_owned(),
        attempt_id: "att01".to_owned(),
        status: "running".to_owned(),
        targets: vec!["//app:server".to_owned()],
        source: Some(legacy_v3_cl.clone()),
        created_at: "2026-11-21T00:00:00Z".to_owned(),
        updated_at: "2026-11-21T00:00:01Z".to_owned(),
    };
    legacy_get
        .validate()
        .expect("TaskGetResponse accepts upgraded v3 CL source");
    let legacy_ws_val = serde_json::to_value(WsMessage::Task {
        operation: Default::default(),
        namespace: "orion.v1".to_owned(),
        version: 1,
        worker_id: "worker01".to_owned(),
        environment_id: "env01".to_owned(),
        task_id: "task01".to_owned(),
        attempt_id: "att01".to_owned(),
        lease_id: "lease01".to_owned(),
        targets: vec!["//app:server".to_owned()],
        source: Some(legacy_v3_cl),
    })
    .expect("encode legacy ws task");
    decode_ws_message(&legacy_ws_val).expect("worker decoder accepts upgraded v3 CL task frame");
}

#[test]
fn task_cancel_response_and_ws_cancel_fixtures_roundtrip() {
    let cancel_with_attempt: TaskCancelResponse = fixture_value("http/task.cancel.success.json");
    cancel_with_attempt.validate().expect("cancel with attempt");
    assert_eq!(cancel_with_attempt.status, "cancelled");
    assert_eq!(cancel_with_attempt.attempt_id.as_deref(), Some("att01"));
    let encoded = serde_json::to_value(&cancel_with_attempt).expect("encode");
    let decoded: TaskCancelResponse = serde_json::from_value(encoded).expect("roundtrip");
    decoded.validate().expect("roundtrip validate");

    let cancel_without_attempt: TaskCancelResponse =
        fixture_value("http/task.cancel.without-attempt.success.json");
    cancel_without_attempt
        .validate()
        .expect("cancel without attempt");
    assert!(cancel_without_attempt.attempt_id.is_none());
    let encoded_none = serde_json::to_value(&cancel_without_attempt).expect("encode none");
    assert!(
        !encoded_none
            .as_object()
            .expect("obj")
            .contains_key("attempt_id"),
        "attempt_id=None must omit key on serialization"
    );

    let cancel_ctor = TaskCancelResponse::cancelled("task01", Some("att01".to_owned()));
    cancel_ctor.validate().expect("ctor validates");
    assert_eq!(cancel_ctor, cancel_with_attempt);

    let ws_cancel_val = fixture_json("ws/cancel.success.json");
    let ws_cancel = decode_ws_message(&ws_cancel_val).expect("ws cancel");
    assert_eq!(ws_cancel.type_name(), "cancel");
    assert!(matches!(ws_cancel, WsMessage::Cancel { .. }));
    let ws_cancel_rt = decode_ws_message(&serde_json::to_value(&ws_cancel).expect("encode"))
        .expect("roundtrip ws cancel");
    assert_eq!(ws_cancel_rt, ws_cancel);
}

#[test]
fn task_list_response_roundtrips_and_validates() {
    let item = TaskSummaryItem {
        operation: Default::default(),
        namespace: "orion.v1".to_owned(),
        version: 1,
        task_id: "task01".to_owned(),
        attempt_id: "att02".to_owned(),
        matched_attempt_id: Some("att01".to_owned()),
        status: "running".to_owned(),
        targets: vec!["//app:server".to_owned()],
        source: Some(TaskSourceRef {
            repo_path: "/project/orion2".to_owned(),
            commit_sha: "a".repeat(40),
            cl_link: Some("cl01".to_owned()),
            ref_name: Some("refs/cl/cl01".to_owned()),
            head_revision: Some(1),
        }),
        created_at: "2026-11-24T00:00:00Z".to_owned(),
        updated_at: "2026-11-24T00:00:01Z".to_owned(),
    };
    let response = TaskListResponse {
        namespace: "orion.v1".to_owned(),
        version: 1,
        items: vec![item],
        next_cursor: Some("2026-11-24T00:00:00Z|task01".to_owned()),
    };
    response.validate().expect("task list response validates");
    let encoded = serde_json::to_value(&response).expect("encode task list");
    let decoded: TaskListResponse = serde_json::from_value(encoded).expect("decode task list");
    decoded.validate().expect("decoded task list validates");
    assert_eq!(decoded, response);

    let item_without_optional = TaskSummaryItem {
        operation: Default::default(),
        namespace: "orion.v1".to_owned(),
        version: 1,
        task_id: "task02".to_owned(),
        attempt_id: "att03".to_owned(),
        matched_attempt_id: None,
        status: "pending".to_owned(),
        targets: vec!["//app:cli".to_owned()],
        source: None,
        created_at: "2026-11-24T00:00:00Z".to_owned(),
        updated_at: "2026-11-24T00:00:01Z".to_owned(),
    };
    let enc_min = serde_json::to_value(&item_without_optional).expect("encode min item");
    let obj = enc_min.as_object().expect("item json object");
    assert!(!obj.contains_key("matched_attempt_id"));
    assert!(!obj.contains_key("source"));

    let mut bad_cursor = response;
    bad_cursor.next_cursor = Some(String::new());
    assert!(bad_cursor.validate().is_err());
}

#[test]
fn worker_session_list_response_roundtrips_and_validates() {
    let item = WorkerSessionItem {
        namespace: "orion.v1".to_owned(),
        version: 1,
        session_id: "sess01".to_owned(),
        worker_id: "worker01".to_owned(),
        hostname: "host01".to_owned(),
        status: "connected".to_owned(),
        connected: true,
        last_seen_at: "2026-11-24T00:00:05Z".to_owned(),
        connected_at: "2026-11-24T00:00:00Z".to_owned(),
    };
    let response = WorkerSessionListResponse {
        namespace: "orion.v1".to_owned(),
        version: 1,
        items: vec![item],
        next_cursor: Some("worker02".to_owned()),
    };
    response.validate().expect("worker list validates");
    let encoded = serde_json::to_value(&response).expect("encode");
    let decoded: WorkerSessionListResponse = serde_json::from_value(encoded).expect("decode");
    decoded.validate().expect("decoded validates");
    assert_eq!(decoded, response);

    let mut bad_status = decoded.clone();
    bad_status.items[0].status = "unknown".to_owned();
    assert!(bad_status.validate().is_err());

    let mut bad_cursor = decoded;
    bad_cursor.next_cursor = Some(String::new());
    assert!(bad_cursor.validate().is_err());
}

#[test]
fn task_operation_is_explicit_only_for_tests_and_rejects_unknown_verbs() {
    use orion_contracts::{TaskCreateRequest, TaskOperation};
    let mut body = serde_json::to_value(TaskCreateRequest::example()).unwrap();
    assert!(body.get("operation").is_none());
    assert_eq!(
        serde_json::from_value::<TaskCreateRequest>(body.clone())
            .unwrap()
            .operation,
        TaskOperation::Build
    );
    for (verb, expected) in [
        ("build", TaskOperation::Build),
        ("test", TaskOperation::Test),
    ] {
        body["operation"] = serde_json::json!(verb);
        let request: TaskCreateRequest = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(request.operation, expected);
        request.validate().unwrap();
    }
    for bad in ["run", "--help", "", "Test"] {
        body["operation"] = serde_json::json!(bad);
        assert!(serde_json::from_value::<TaskCreateRequest>(body.clone()).is_err());
    }
    body["operation"] = serde_json::json!("test");
    for bad in ["--", "@args", "//", "//:t --flag", "//:t\n"] {
        body["targets"] = serde_json::json!([bad]);
        let request: TaskCreateRequest = serde_json::from_value(body.clone()).unwrap();
        assert!(request.validate().is_err());
    }
}
