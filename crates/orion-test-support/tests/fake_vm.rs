use orion_test_support::{FakeVmAdapter, FakeVmStatus, Generator, VirtualClock};

#[test]
fn create_and_status_are_seeded() {
    let generator = Generator::new(9);
    let env = generator.contracts("vm-a").task_request.environment_id;
    let mut left = FakeVmAdapter::new(9);
    let mut right = FakeVmAdapter::new(9);
    let a = left.create(&env, "box");
    let b = right.create(&env, "box");
    assert_eq!(a, b);
    assert_eq!(left.status(&a), Some(FakeVmStatus::Running));
    assert_eq!(right.status(&b), Some(FakeVmStatus::Running));
}

#[test]
fn create_is_idempotent_for_the_same_name() {
    let mut adapter = FakeVmAdapter::new(3);
    let first = adapter.create("env01", "box");
    let second = adapter.create("env01", "box");
    assert_eq!(first, second);
    assert_eq!(adapter.outstanding(), 1);
}

#[test]
fn replace_failure_is_injected() {
    let mut adapter = FakeVmAdapter::new(4);
    let id = adapter.create("env01", "box");
    adapter.inject_replace_failure();
    adapter.replace(&id).expect_err("replace");
    assert_eq!(adapter.status(&id), Some(FakeVmStatus::Failed));
    assert_eq!(adapter.outstanding(), 1);
}

#[test]
fn shutdown_failure_and_timeout() {
    let mut clock = VirtualClock::new(0);
    let mut adapter = FakeVmAdapter::new(5);
    let fail_id = adapter.create("env01", "fail");
    adapter.inject_shutdown_failure();
    adapter
        .shutdown(&fail_id, clock)
        .expect_err("shutdown fail");
    assert_eq!(adapter.status(&fail_id), Some(FakeVmStatus::Failed));

    let timeout_id = adapter.create("env01", "slow");
    adapter.shutdown(&timeout_id, clock).unwrap();
    clock.advance(1_001);
    adapter.observe(clock);
    adapter
        .complete_shutdown(&timeout_id, clock)
        .expect_err("timeout");
    assert_eq!(adapter.status(&timeout_id), Some(FakeVmStatus::Failed));
}

#[test]
fn cleanup_releases_fake_resources() {
    let mut clock = VirtualClock::new(0);
    let mut adapter = FakeVmAdapter::new(6);
    let id = adapter.create("env01", "box");
    adapter.shutdown(&id, clock).unwrap();
    adapter.complete_shutdown(&id, clock).unwrap();
    assert_eq!(adapter.status(&id), Some(FakeVmStatus::Stopped));
    adapter.cleanup(&id).unwrap();
    assert_eq!(adapter.status(&id), None);
    assert_eq!(adapter.outstanding(), 0);
}
