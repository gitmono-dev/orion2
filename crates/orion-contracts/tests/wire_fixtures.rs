#[path = "support/mod.rs"]
mod support;

use orion_contracts::{
    ErrorEnvelope, INVENTORY, ImageObjectKey, JwtClaims, JwtPolicy, LogManifest,
    LogManifestObjectKey, LogObjectKey, SERVER_HTTP_JWT_POLICY, SERVER_RUNNER_JWT_POLICY,
    TEST_JWT_POLICY, TaskCreateRequest, TaskCreateResponse, decode_sse_event, decode_ws_message,
    encode_sse_event, parse_resume_cursor,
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
            "jwt.server.http" => {
                let claims: JwtClaims = fixture_value(item.success_fixture);
                claims
                    .validate(1_700_000_000, &SERVER_HTTP_JWT_POLICY)
                    .expect("server http jwt success");
            }
            "jwt.server.runner" => {
                let claims: JwtClaims = fixture_value(item.success_fixture);
                claims
                    .validate(1_700_000_000, &SERVER_RUNNER_JWT_POLICY)
                    .expect("server runner jwt success");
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
fn server_jwt_policies_match_adr() {
    assert_eq!(
        SERVER_HTTP_JWT_POLICY,
        JwtPolicy {
            iss: "https://orion.test/issuer",
            aud: "orion.v1.server",
            allowed_scopes: &["task.write", "task.read", "log.read"],
            max_ttl_secs: 900,
        }
    );
    assert_eq!(
        SERVER_RUNNER_JWT_POLICY,
        JwtPolicy {
            iss: "https://orion.test/issuer",
            aud: "orion.v1.server",
            allowed_scopes: &["runner.connect"],
            max_ttl_secs: 900,
        }
    );
}

#[test]
fn test_jwt_policy_is_unchanged() {
    assert_eq!(TEST_JWT_POLICY.aud, "orion.v1.scheduler");
    assert_eq!(TEST_JWT_POLICY.allowed_scopes, &["runner.dispatch"]);
}

#[test]
fn sse_resume_success_cursor_parses() {
    let value: Value = fixture_json("sse/resume.success.json");
    let cursor = value["cursor"].as_str().expect("cursor");
    assert_eq!(parse_resume_cursor(cursor).expect("resume"), 3);
}
