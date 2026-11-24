#[path = "support/mod.rs"]
mod support;

use orion_contracts::{
    ErrorEnvelope, INVENTORY, ImageObjectKey, JwtClaims, LogManifest, LogManifestObjectKey,
    LogObjectKey, SERVER_HTTP_JWT_POLICY, SERVER_RUNNER_JWT_POLICY, TEST_JWT_POLICY,
    TaskCreateRequest, decode_sse_event, decode_ws_message, encode_sse_event, parse_resume_cursor,
};
use serde_json::Value;

use support::{fixture_json, fixture_value};

const NOW: i64 = 1_700_000_000;

#[test]
fn rejects_malformed_and_unknown_ws_type() {
    assert!(serde_json::from_str::<Value>("{").is_err());

    let err = decode_ws_message(&serde_json::json!({"namespace":"orion.v1","version":1}))
        .expect_err("missing type");
    assert_eq!(err.code(), ErrorEnvelope::MALFORMED);

    let unknown = fixture_json("ws/unknown-type.rejection.json");
    let err = decode_ws_message(&unknown).expect_err("unknown type");
    assert_eq!(err.code(), ErrorEnvelope::UNKNOWN_TYPE);
}

#[test]
fn lease_id_is_required_on_task_ack_output_complete_and_target_status() {
    let required = [
        "ws/task.success.json",
        "ws/ack.success.json",
        "ws/output.success.json",
        "ws/complete.success.json",
        "ws/target-status.success.json",
        "ws/cancel.success.json",
    ];
    for path in required {
        let mut value = fixture_json(path);
        value.as_object_mut().expect("object").remove("lease_id");
        decode_ws_message(&value).expect_err(path);
    }
    decode_ws_message(&fixture_json("ws/register.success.json")).expect("register");
    decode_ws_message(&fixture_json("ws/heartbeat.success.json")).expect("heartbeat");
    decode_ws_message(&fixture_json("ws/target-status.success.json")).expect("target status");
}

#[test]
fn rejects_empty_task_targets() {
    let request: TaskCreateRequest = fixture_value("http/task.create.rejection.empty-targets.json");
    let err = request.validate().expect_err("empty targets");
    assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
}

#[test]
fn rejects_illegal_sse_sequence_and_cursor() {
    let zero = fixture_json("sse/log.chunk.rejection.sequence-zero.json");
    let err = decode_sse_event(&zero).expect_err("sequence zero");
    assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);

    let cursor = fixture_json("sse/resume.rejection.illegal-cursor.json");
    let err = parse_resume_cursor(cursor["cursor"].as_str().expect("cursor"))
        .expect_err("illegal cursor");
    assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
}

#[test]
fn rejects_wrong_iss_aud_scope_expired_and_nbf() {
    let expired: JwtClaims = fixture_value("jwt/expired.rejection.json");
    assert_eq!(
        expired.validate(NOW, &TEST_JWT_POLICY).unwrap_err().code(),
        ErrorEnvelope::INVALID_JWT
    );

    let nbf: JwtClaims = fixture_value("jwt/nbf.rejection.json");
    assert_eq!(
        nbf.validate(NOW, &TEST_JWT_POLICY).unwrap_err().code(),
        ErrorEnvelope::INVALID_JWT
    );

    let iss: JwtClaims = fixture_value("jwt/iss.rejection.json");
    assert_eq!(
        iss.validate(NOW, &TEST_JWT_POLICY).unwrap_err().code(),
        ErrorEnvelope::INVALID_JWT
    );

    let aud: JwtClaims = fixture_value("jwt/aud.rejection.json");
    assert_eq!(
        aud.validate(NOW, &TEST_JWT_POLICY).unwrap_err().code(),
        ErrorEnvelope::INVALID_JWT
    );

    let scope: JwtClaims = fixture_value("jwt/scope.rejection.json");
    assert_eq!(
        scope.validate(NOW, &TEST_JWT_POLICY).unwrap_err().code(),
        ErrorEnvelope::INVALID_JWT
    );
}

#[test]
fn server_jwt_policies_match_adr_and_reject_scheduler_claims() {
    assert_eq!(TEST_JWT_POLICY.aud, "orion.v1.scheduler");
    assert_eq!(
        SERVER_HTTP_JWT_POLICY.allowed_scopes,
        ["task.write", "task.read", "log.read"]
    );
    assert_eq!(SERVER_RUNNER_JWT_POLICY.allowed_scopes, ["runner.connect"]);
    for policy in [SERVER_HTTP_JWT_POLICY, SERVER_RUNNER_JWT_POLICY] {
        assert_eq!(policy.iss, "https://orion.test/issuer");
        assert_eq!(policy.aud, "orion.v1.server");
        assert_eq!(policy.max_ttl_secs, 900);
        let claims: JwtClaims = fixture_value("jwt/scope.rejection.json");
        assert_eq!(
            claims.validate(NOW, &policy).unwrap_err().code(),
            ErrorEnvelope::INVALID_JWT
        );
    }
}

#[test]
fn rejects_illegal_object_key_and_environment_boundary() {
    let traversal = fixture_json("object-key/traversal.rejection.json");
    let err = LogObjectKey::parse(traversal["key"].as_str().expect("key")).expect_err("traversal");
    assert_eq!(err.code(), ErrorEnvelope::ILLEGAL_OBJECT_KEY);

    let boundary = fixture_json("object-key/environment-boundary.rejection.json");
    let parsed = LogObjectKey::parse(boundary["key"].as_str().expect("key")).expect("parse");
    let err = parsed
        .validate_environment_boundary(boundary["expected_environment_id"].as_str().expect("env"))
        .expect_err("boundary");
    assert_eq!(err.code(), ErrorEnvelope::ENVIRONMENT_BOUNDARY);
}

#[test]
fn image_object_key_success_fixture_roundtrips_from_inventory() {
    let item = INVENTORY
        .iter()
        .find(|item| item.id == "object_key.image")
        .expect("object_key.image inventory");
    assert_eq!(item.test_target, "rejection_cases");
    let value = fixture_json(item.success_fixture);
    let key = value["key"].as_str().expect("key");
    let parsed = ImageObjectKey::parse(key).expect("image success fixture");
    assert_eq!(parsed.to_key(), key);
    assert_eq!(parsed.digest(), format!("sha256:{}", parsed.digest_hex));
}

#[test]
fn rejects_illegal_image_object_key_and_environment_boundary() {
    let traversal = fixture_json("object-key/image.traversal.rejection.json");
    let err = ImageObjectKey::parse(traversal["key"].as_str().expect("key"))
        .expect_err("image traversal");
    assert_eq!(err.code(), ErrorEnvelope::ILLEGAL_OBJECT_KEY);

    let non_sha = fixture_json("object-key/image.non-sha256.rejection.json");
    let err = ImageObjectKey::parse(non_sha["key"].as_str().expect("key"))
        .expect_err("non-sha256 image key");
    assert_eq!(err.code(), ErrorEnvelope::ILLEGAL_OBJECT_KEY);

    let boundary = fixture_json("object-key/image.environment-boundary.rejection.json");
    let parsed =
        ImageObjectKey::parse(boundary["key"].as_str().expect("key")).expect("parse image key");
    let err = parsed
        .validate_environment_boundary(boundary["expected_environment_id"].as_str().expect("env"))
        .expect_err("image boundary");
    assert_eq!(err.code(), ErrorEnvelope::ENVIRONMENT_BOUNDARY);
}

#[test]
fn rejects_error_envelope_missing_code() {
    let envelope: ErrorEnvelope = fixture_value("error/envelope.rejection.missing-code.json");
    let err = envelope.validate().expect_err("missing code");
    assert_eq!(err.code(), ErrorEnvelope::MALFORMED);
}

#[test]
fn persistence_error_codes_are_conflict_and_not_found() {
    let conflict: ErrorEnvelope = fixture_value("error/conflict.success.json");
    conflict.validate().expect("conflict envelope");
    assert_eq!(conflict.code(), ErrorEnvelope::CONFLICT);

    let not_found: ErrorEnvelope = fixture_value("error/not_found.success.json");
    not_found.validate().expect("not_found envelope");
    assert_eq!(not_found.code(), ErrorEnvelope::NOT_FOUND);

    let stale: ErrorEnvelope = fixture_value("error/stale_lease.success.json");
    stale.validate().expect("stale_lease envelope");
    assert_eq!(stale.code(), ErrorEnvelope::STALE_LEASE);

    let unavailable: ErrorEnvelope = fixture_value("error/unavailable.success.json");
    unavailable.validate().expect("unavailable envelope");
    assert_eq!(unavailable.code(), ErrorEnvelope::UNAVAILABLE);
}

#[test]
fn rejects_illegal_manifest_object_key_and_environment_boundary() {
    let traversal = fixture_json("object-key/log.manifest.traversal.rejection.json");
    let err = LogManifestObjectKey::parse(traversal["key"].as_str().expect("key"))
        .expect_err("manifest traversal");
    assert_eq!(err.code(), ErrorEnvelope::ILLEGAL_OBJECT_KEY);

    let absolute = fixture_json("object-key/log.manifest.absolute.rejection.json");
    let err = LogManifestObjectKey::parse(absolute["key"].as_str().expect("key"))
        .expect_err("manifest absolute");
    assert_eq!(err.code(), ErrorEnvelope::ILLEGAL_OBJECT_KEY);

    let boundary = fixture_json("object-key/log.manifest.environment-boundary.rejection.json");
    let parsed =
        LogManifestObjectKey::parse(boundary["key"].as_str().expect("key")).expect("parse");
    let err = parsed
        .validate_environment_boundary(boundary["expected_environment_id"].as_str().expect("env"))
        .expect_err("manifest boundary");
    assert_eq!(err.code(), ErrorEnvelope::ENVIRONMENT_BOUNDARY);
}

#[test]
fn log_manifest_rejects_zero_last_sequence_and_success_validates() {
    let success: LogManifest = fixture_value("log/manifest.success.json");
    success.validate().expect("manifest success");
    assert_eq!(success.last_sequence, 1);

    let zero: LogManifest = fixture_value("log/manifest.rejection.sequence-zero.json");
    let err = zero.validate().expect_err("zero last_sequence");
    assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
}

#[test]
fn encode_sse_event_writes_id_event_data_frame() {
    let value = fixture_json("sse/log.chunk.success.json");
    let event = decode_sse_event(&value).expect("chunk");
    let frame = encode_sse_event(&event);
    assert!(frame.starts_with("id: 1\nevent: log.chunk\ndata: "));
    assert!(frame.contains("\"type\":\"log.chunk\""));
    assert!(frame.ends_with("\n\n"));

    let complete_value = fixture_json("sse/log.complete.success.json");
    let complete = decode_sse_event(&complete_value).expect("complete");
    let complete_frame = encode_sse_event(&complete);
    assert!(complete_frame.starts_with("id: 2\nevent: log.complete\ndata: "));
    assert!(complete_frame.contains("\"type\":\"log.complete\""));
    assert!(complete_frame.ends_with("\n\n"));

    let zero = fixture_json("sse/log.chunk.rejection.sequence-zero.json");
    let err = decode_sse_event(&zero).expect_err("zero");
    assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
}

#[test]
fn rejects_invalid_task_source_ref_fixtures_and_edge_cases() {
    // Rejection fixtures
    let bad_repo: TaskCreateRequest =
        fixture_value("http/task.create.rejection.invalid-repo-path.json");
    assert_eq!(
        bad_repo.validate().expect_err("bad repo_path").code(),
        ErrorEnvelope::INVALID_REQUEST
    );

    let bad_sha: TaskCreateRequest =
        fixture_value("http/task.create.rejection.invalid-commit-sha.json");
    assert_eq!(
        bad_sha.validate().expect_err("uppercase sha").code(),
        ErrorEnvelope::INVALID_REQUEST
    );

    let bad_ref: TaskCreateRequest =
        fixture_value("http/task.create.rejection.invalid-ref-name.json");
    assert_eq!(
        bad_ref.validate().expect_err("leading dash ref").code(),
        ErrorEnvelope::INVALID_REQUEST
    );

    let unknown_field = fixture_json("http/task.create.rejection.unknown-source-field.json");
    assert!(
        serde_json::from_value::<TaskCreateRequest>(unknown_field).is_err(),
        "deny_unknown_fields must reject unknown keys in TaskSourceRef"
    );

    // Additional edge cases on repo_path, commit_sha, cl_link, ref_name, and WsMessage::Task
    use orion_contracts::TaskSourceRef;
    let valid_sha40 = "a".repeat(40);
    let valid_root = TaskSourceRef {
        repo_path: "/".to_owned(),
        commit_sha: valid_sha40.clone(),
        cl_link: None,
        ref_name: None,
        head_revision: None,
    };
    valid_root.validate().expect("root '/' repo_path is valid");

    for bad_path in [
        "",
        "relative/path",
        "/foo/../bar",
        "/foo\\bar",
        "/foo bar",
        "/foo@bar",
        "/foo?bar",
        "/foo#bar",
        "/foo\0bar",
        &format!("/{}", "a".repeat(512)),
    ] {
        let s = TaskSourceRef {
            repo_path: bad_path.to_owned(),
            commit_sha: valid_sha40.clone(),
            cl_link: None,
            ref_name: None,
            head_revision: None,
        };
        assert_eq!(
            s.validate().expect_err(bad_path).code(),
            ErrorEnvelope::INVALID_REQUEST
        );
    }

    for bad_commit in ["", "abc", &"a".repeat(39), &"a".repeat(41), &"g".repeat(40)] {
        let s = TaskSourceRef {
            repo_path: "/repo".to_owned(),
            commit_sha: bad_commit.to_owned(),
            cl_link: None,
            ref_name: None,
            head_revision: None,
        };
        assert_eq!(
            s.validate().expect_err(bad_commit).code(),
            ErrorEnvelope::INVALID_REQUEST
        );
    }

    for bad_ref_name in [
        "",
        "-flag",
        "refs/heads/a..b",
        "refs/heads/a\\b",
        "refs/heads/a b",
        "refs/heads/a\nb",
        "refs/heads/\u{FEFF}main",
        &"r".repeat(257),
    ] {
        let s = TaskSourceRef {
            repo_path: "/repo".to_owned(),
            commit_sha: valid_sha40.clone(),
            cl_link: None,
            ref_name: Some(bad_ref_name.to_owned()),
            head_revision: None,
        };
        assert_eq!(
            s.validate().expect_err(bad_ref_name).code(),
            ErrorEnvelope::INVALID_REQUEST
        );
    }

    let bad_cl = TaskSourceRef {
        repo_path: "/repo".to_owned(),
        commit_sha: valid_sha40.clone(),
        cl_link: Some("../bad".to_owned()),
        ref_name: None,
        head_revision: Some(1),
    };
    assert_eq!(
        bad_cl.validate().expect_err("bad cl_link").code(),
        ErrorEnvelope::INVALID_REQUEST
    );

    // CLB-04 head_revision coupling checks:
    // 1. cl_link present without head_revision -> invalid_request
    let missing_rev = TaskSourceRef {
        repo_path: "/repo".to_owned(),
        commit_sha: valid_sha40.clone(),
        cl_link: Some("cl01".to_owned()),
        ref_name: Some("refs/cl/cl01".to_owned()),
        head_revision: None,
    };
    assert_eq!(
        missing_rev
            .validate()
            .expect_err("cl_link without head_revision")
            .code(),
        ErrorEnvelope::INVALID_REQUEST
    );

    // 2. cl_link present with head_revision <= 0 -> invalid_request
    for bad_rev in [0_i64, -1_i64] {
        let s = TaskSourceRef {
            repo_path: "/repo".to_owned(),
            commit_sha: valid_sha40.clone(),
            cl_link: Some("cl01".to_owned()),
            ref_name: Some("refs/cl/cl01".to_owned()),
            head_revision: Some(bad_rev),
        };
        assert_eq!(
            s.validate().expect_err("non-positive head_revision").code(),
            ErrorEnvelope::INVALID_REQUEST
        );
    }

    // 3. cl_link absent with head_revision present -> invalid_request
    let orphan_rev = TaskSourceRef {
        repo_path: "/repo".to_owned(),
        commit_sha: valid_sha40.clone(),
        cl_link: None,
        ref_name: Some("refs/heads/main".to_owned()),
        head_revision: Some(1),
    };
    assert_eq!(
        orphan_rev
            .validate()
            .expect_err("head_revision without cl_link")
            .code(),
        ErrorEnvelope::INVALID_REQUEST
    );

    // WsMessage::Task with invalid source is rejected by decode_ws_message
    let mut bad_ws = fixture_json("ws/task.with-source.success.json");
    bad_ws["source"]["commit_sha"] = Value::String("not-hex".to_owned());
    assert_eq!(
        decode_ws_message(&bad_ws)
            .expect_err("ws bad source")
            .code(),
        ErrorEnvelope::INVALID_REQUEST
    );
}

#[test]
fn rejects_invalid_task_cancel_response_and_ws_cancel_fixtures() {
    use orion_contracts::TaskCancelResponse;

    let missing_lease = fixture_json("ws/cancel.rejection.missing-lease-id.json");
    assert_eq!(
        decode_ws_message(&missing_lease)
            .expect_err("ws cancel missing lease_id")
            .code(),
        ErrorEnvelope::MALFORMED
    );

    let mut bad_cancel_id = fixture_json("ws/cancel.success.json");
    bad_cancel_id["lease_id"] = Value::String("a..b".to_owned());
    assert_eq!(
        decode_ws_message(&bad_cancel_id)
            .expect_err("ws cancel double-dot lease_id")
            .code(),
        ErrorEnvelope::INVALID_REQUEST
    );

    let mut bad_cancel_ns = fixture_json("ws/cancel.success.json");
    bad_cancel_ns["namespace"] = Value::String("orion.v2".to_owned());
    assert_eq!(
        decode_ws_message(&bad_cancel_ns)
            .expect_err("ws cancel wrong namespace")
            .code(),
        ErrorEnvelope::INVALID_NAMESPACE
    );

    let mut bad_cancel_ver = fixture_json("ws/cancel.success.json");
    bad_cancel_ver["version"] = Value::from(2);
    assert_eq!(
        decode_ws_message(&bad_cancel_ver)
            .expect_err("ws cancel wrong version")
            .code(),
        ErrorEnvelope::INVALID_SCHEMA_VERSION
    );

    let mut bad_http_cancel: TaskCancelResponse = fixture_value("http/task.cancel.success.json");
    bad_http_cancel.task_id = "a..b".to_owned();
    assert_eq!(
        bad_http_cancel
            .validate()
            .expect_err("cancel double-dot task_id")
            .code(),
        ErrorEnvelope::INVALID_REQUEST
    );
    bad_http_cancel.task_id = "task01".to_owned();
    bad_http_cancel.namespace = "orion.v2".to_owned();
    assert_eq!(
        bad_http_cancel
            .validate()
            .expect_err("cancel wrong namespace")
            .code(),
        ErrorEnvelope::INVALID_NAMESPACE
    );
    bad_http_cancel.namespace = "orion.v1".to_owned();
    bad_http_cancel.version = 2;
    assert_eq!(
        bad_http_cancel
            .validate()
            .expect_err("cancel wrong version")
            .code(),
        ErrorEnvelope::INVALID_SCHEMA_VERSION
    );

    let mut unknown_ws_cancel = fixture_json("ws/cancel.success.json");
    unknown_ws_cancel["extra"] = Value::Bool(true);
    assert_eq!(
        decode_ws_message(&unknown_ws_cancel)
            .expect_err("ws cancel unknown field")
            .code(),
        ErrorEnvelope::MALFORMED
    );

    let bad_status: TaskCancelResponse =
        fixture_value("http/task.cancel.rejection.invalid-status.json");
    assert_eq!(
        bad_status.validate().expect_err("invalid status").code(),
        ErrorEnvelope::INVALID_REQUEST
    );

    let unknown_cancel = fixture_json("http/task.cancel.rejection.unknown-field.json");
    assert!(
        serde_json::from_value::<TaskCancelResponse>(unknown_cancel).is_err(),
        "deny_unknown_fields must reject unknown keys in TaskCancelResponse"
    );
}
