use orion_contracts::decode_ws_message;
use orion_test_support::{GeneratedContracts, Generator};

#[test]
fn same_seed_reproduces_ids_and_payloads() {
    let left = Generator::new(42).contracts("run-a");
    let right = Generator::new(42).contracts("run-a");
    assert_eq!(left, right);
    assert_eq!(
        Generator::new(42).run_id("alpha"),
        Generator::new(42).run_id("alpha")
    );
}

#[test]
fn different_run_ids_do_not_collide() {
    let generator = Generator::new(7);
    let a = generator.contracts("run-a");
    let b = generator.contracts("run-b");
    assert_ne!(a.correlation_id, b.correlation_id);
    assert_ne!(a.task_request.environment_id, b.task_request.environment_id);
    assert_ne!(
        generator.scratch_object_key("run-a", "scratch.txt"),
        generator.scratch_object_key("run-b", "scratch.txt")
    );
    assert!(
        generator
            .scratch_object_key("run-a", "scratch.txt")
            .starts_with("run/run-a/")
    );
}

#[test]
fn generated_payloads_pass_contracts_validators() {
    let generated: GeneratedContracts = Generator::new(99).contracts("seeded-run");
    generated.validate().expect("generated contracts");
    let encoded = serde_json::to_value(&generated.ws_register).expect("encode ws");
    decode_ws_message(&encoded).expect("ws validator");
    generated.task_request.validate().expect("task request");
}
