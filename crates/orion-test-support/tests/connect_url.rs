use orion_test_support::postgres_connect_url;

#[test]
fn loopback_url_debug_and_display_redact_password() {
    let password = "super-secret-pg-password";
    let url = postgres_connect_url("127.0.0.1", "5432", "orion2", "orion2", password)
        .expect("loopback url");
    let debug = format!("{url:?}");
    let display = format!("{url}");
    assert!(!debug.contains(password), "Debug leaked password: {debug}");
    assert!(
        !display.contains(password),
        "Display leaked password: {display}"
    );
    assert!(debug.contains("127.0.0.1"));
    assert!(debug.contains("***"));
    let raw = url.as_url();
    assert!(raw.contains(password));
    assert!(raw.starts_with("postgres://orion2:"));
}

#[test]
fn rejects_non_loopback_hosts() {
    let err =
        postgres_connect_url("8.8.8.8", "5432", "orion2", "orion2", "pw").expect_err("remote host");
    assert!(err.to_string().contains("127.0.0.1"));

    let localhost =
        postgres_connect_url("localhost", "5432", "orion2", "orion2", "pw").expect_err("localhost");
    assert!(localhost.to_string().contains("127.0.0.1"));
}

#[test]
fn rejects_empty_password_and_bad_port() {
    postgres_connect_url("127.0.0.1", "5432", "orion2", "orion2", "").expect_err("empty password");
    postgres_connect_url("127.0.0.1", "not-a-port", "orion2", "orion2", "pw")
        .expect_err("bad port");
}
