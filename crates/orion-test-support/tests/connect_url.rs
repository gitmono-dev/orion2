use orion_test_support::{postgres_connect_url, s3_connect};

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

#[test]
fn loopback_s3_debug_and_display_redact_secret() {
    let secret = "super-secret-s3-secret";
    let connect =
        s3_connect("http://127.0.0.1:9000", "orion2-test", "access", secret).expect("loopback s3");
    let debug = format!("{connect:?}");
    let display = format!("{connect}");
    assert!(!debug.contains(secret), "Debug leaked secret: {debug}");
    assert!(
        !display.contains(secret),
        "Display leaked secret: {display}"
    );
    assert!(debug.contains("127.0.0.1"));
    assert!(debug.contains("***"));
    assert_eq!(connect.secret(), secret);
    assert_eq!(connect.endpoint(), "http://127.0.0.1:9000");
    assert_eq!(connect.bucket(), "orion2-test");
    assert_eq!(connect.access_key_id(), "access");
}

#[test]
fn s3_rejects_non_loopback_and_non_http_endpoints() {
    let err = s3_connect("http://8.8.8.8:9000", "bucket", "ak", "sk").expect_err("remote host");
    assert!(err.to_string().contains("127.0.0.1"));

    let localhost =
        s3_connect("http://localhost:9000", "bucket", "ak", "sk").expect_err("localhost");
    assert!(localhost.to_string().contains("127.0.0.1"));

    let mega = s3_connect("http://mega.example:9000", "bucket", "ak", "sk").expect_err("mega");
    assert!(mega.to_string().contains("127.0.0.1"));

    let https = s3_connect("https://127.0.0.1:9000", "bucket", "ak", "sk").expect_err("https");
    assert!(https.to_string().contains("127.0.0.1"));
}

#[test]
fn s3_rejects_empty_secret_and_bad_port() {
    s3_connect("http://127.0.0.1:9000", "bucket", "ak", "").expect_err("empty secret");
    s3_connect("http://127.0.0.1:not-a-port", "bucket", "ak", "sk").expect_err("bad port");
    s3_connect("http://127.0.0.1:0", "bucket", "ak", "sk").expect_err("port zero");
}
