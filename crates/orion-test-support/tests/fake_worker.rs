use std::path::PathBuf;

use orion_contracts::{JwtClaims, TEST_JWT_POLICY, WsMessage, decode_ws_message};
use orion_test_support::{FakeWorker, FakeWorkerEvent, VirtualClock};

fn fixture(rel: &str) -> serde_json::Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../orion-contracts/fixtures")
        .join(rel);
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
    serde_json::from_str(&raw).expect("fixture json")
}

fn claims(rel: &str) -> JwtClaims {
    serde_json::from_value(fixture(rel)).expect("jwt claims")
}

fn ws(rel: &str) -> WsMessage {
    decode_ws_message(&fixture(rel)).expect("ws fixture")
}

#[test]
fn register_success_from_fixtures() {
    let clock = VirtualClock::new(0);
    let register = ws("ws/register.success.json");
    let claims = claims("jwt/claims.success.json");
    let mut worker = FakeWorker::new("worker01", "env01", clock);
    worker
        .register(&register, &claims, 1_700_000_010, &TEST_JWT_POLICY)
        .expect("register");
    assert!(worker.is_registered());
    assert_eq!(worker.events(), &[FakeWorkerEvent::Registered]);
}

#[test]
fn auth_rejection_from_fixture() {
    let clock = VirtualClock::new(0);
    let register = ws("ws/register.success.json");
    let claims = claims("jwt/iss.rejection.json");
    let mut worker = FakeWorker::new("worker01", "env01", clock);
    let err = worker
        .register(&register, &claims, 1_700_000_010, &TEST_JWT_POLICY)
        .expect_err("iss");
    assert_eq!(err.code(), orion_contracts::ErrorEnvelope::INVALID_JWT);
    assert!(!worker.is_registered());
    assert!(matches!(
        worker.events(),
        [FakeWorkerEvent::AuthRejected { .. }]
    ));
}

#[test]
fn disconnect_and_reconnect() {
    let mut clock = VirtualClock::new(10);
    let register = ws("ws/register.success.json");
    let claims = claims("jwt/claims.success.json");
    let mut worker = FakeWorker::new("worker01", "env01", clock);
    worker
        .register(&register, &claims, 1_700_000_010, &TEST_JWT_POLICY)
        .unwrap();
    worker.disconnect();
    assert!(!worker.is_connected());
    assert!(!worker.is_registered());
    clock.advance(50);
    worker.reconnect(clock);
    assert!(worker.is_connected());
    assert!(!worker.is_registered());
    worker
        .assign(&ws("ws/task.success.json"))
        .expect_err("must register again after reconnect");
    worker
        .register(&register, &claims, 1_700_000_010, &TEST_JWT_POLICY)
        .unwrap();
    assert!(worker.is_registered());
    assert_eq!(
        worker.events(),
        &[
            FakeWorkerEvent::Registered,
            FakeWorkerEvent::Disconnected,
            FakeWorkerEvent::Reconnected,
            FakeWorkerEvent::Registered,
        ]
    );
}

#[test]
fn virtual_clock_timeout() {
    let mut clock = VirtualClock::new(0);
    let register = ws("ws/register.success.json");
    let claims = claims("jwt/claims.success.json");
    let heartbeat = ws("ws/heartbeat.success.json");
    let mut worker = FakeWorker::new("worker01", "env01", clock);
    worker
        .register(&register, &claims, 1_700_000_010, &TEST_JWT_POLICY)
        .unwrap();
    worker.heartbeat(clock, &heartbeat).unwrap();
    clock.advance(1_001);
    worker.observe(clock);
    assert!(!worker.is_connected());
    assert!(!worker.is_registered());
    assert!(worker.events().contains(&FakeWorkerEvent::TimedOut));
}

#[test]
fn foreign_assignment_is_rejected() {
    let clock = VirtualClock::new(0);
    let register = ws("ws/register.success.json");
    let claims = claims("jwt/claims.success.json");
    let mut task = fixture("ws/task.success.json");
    task["worker_id"] = serde_json::json!("worker99");
    let task = decode_ws_message(&task).expect("foreign task");
    let mut worker = FakeWorker::new("worker01", "env01", clock);
    worker
        .register(&register, &claims, 1_700_000_010, &TEST_JWT_POLICY)
        .unwrap();
    worker.assign(&task).expect_err("foreign");
    assert_eq!(
        worker.events().last(),
        Some(&FakeWorkerEvent::ForeignAssignmentRejected)
    );
}

#[test]
fn stale_completion_is_rejected() {
    let clock = VirtualClock::new(0);
    let register = ws("ws/register.success.json");
    let claims = claims("jwt/claims.success.json");
    let task = ws("ws/task.success.json");
    let complete = ws("ws/complete.success.json");
    let mut stale = fixture("ws/complete.success.json");
    stale["attempt_id"] = serde_json::json!("att99");
    let stale = decode_ws_message(&stale).expect("stale complete");
    let mut worker = FakeWorker::new("worker01", "env01", clock);
    worker
        .register(&register, &claims, 1_700_000_010, &TEST_JWT_POLICY)
        .unwrap();
    worker.assign(&task).unwrap();
    worker.complete(&stale).expect_err("stale attempt");
    worker.complete(&complete).unwrap();
    worker.complete(&complete).expect_err("already complete");
    assert!(
        worker
            .events()
            .iter()
            .filter(|event| matches!(event, FakeWorkerEvent::StaleCompletionRejected))
            .count()
            >= 2
    );
}
