use orion_test_support::{Generator, InfraSession};

#[test]
#[ignore = "requires test infrastructure"]
fn infra_scratch_is_isolated_and_cleaned() {
    let session = InfraSession::from_env().expect("test infra must be ready");
    session
        .assert_fresh_public_schema()
        .expect("fresh db has no domain tables");

    let generator = Generator::new(11);
    let marker = format!("scratch-{}", session.run_id());
    session
        .with_scratch_table(|session| {
            session.insert_scratch_row(&marker)?;
            assert_eq!(session.scratch_row_count()?, 1);
            Ok(())
        })
        .expect("scratch table cleanup");

    session
        .assert_fresh_public_schema()
        .expect("scratch table must be dropped");

    let object = session
        .put_scratch(generator, "probe.txt", &marker)
        .expect("signed put");
    assert_eq!(
        object.key,
        generator.scratch_object_key(session.run_id(), "probe.txt")
    );
    let got = session.get_scratch(&object.key).expect("signed get");
    assert!(got.contains(&marker), "got {got:?}");
    session
        .assert_foreign_prefix_empty()
        .expect("foreign prefix isolation");
    session.delete_scratch(&object.key).expect("signed delete");
}
