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
fn server_policies_reject_scheduler_audience_and_foreign_scopes() {
    let scheduler_aud: JwtClaims = fixture_value("jwt/server-scheduler-aud.rejection.json");
    for policy in [&SERVER_HTTP_JWT_POLICY, &SERVER_RUNNER_JWT_POLICY] {
        assert_eq!(
            scheduler_aud.validate(NOW, policy).unwrap_err().code(),
            ErrorEnvelope::INVALID_JWT
        );
    }

    let runner_scope: JwtClaims = fixture_value("jwt/server-runner-scope.rejection.json");
    assert_eq!(
        runner_scope
            .validate(NOW, &SERVER_RUNNER_JWT_POLICY)
            .unwrap_err()
            .code(),
        ErrorEnvelope::INVALID_JWT
    );
    runner_scope
        .validate(NOW, &SERVER_HTTP_JWT_POLICY)
        .expect("task.read is a valid server http scope");

    let http: JwtClaims = fixture_value("jwt/server-http.success.json");
    assert_eq!(
        http.validate(NOW, &SERVER_RUNNER_JWT_POLICY)
            .unwrap_err()
            .code(),
        ErrorEnvelope::INVALID_JWT
    );

    let runner: JwtClaims = fixture_value("jwt/server-runner.success.json");
    assert_eq!(
        runner
            .validate(NOW, &SERVER_HTTP_JWT_POLICY)
            .unwrap_err()
            .code(),
        ErrorEnvelope::INVALID_JWT
    );

    let test_claims: JwtClaims = fixture_value("jwt/claims.success.json");
    for policy in [&SERVER_HTTP_JWT_POLICY, &SERVER_RUNNER_JWT_POLICY] {
        assert_eq!(
            test_claims.validate(NOW, policy).unwrap_err().code(),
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
