use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

use orion_test_support::InfraSession;

struct TestProcess(Child);

impl Drop for TestProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn server_binary() -> String {
    std::env::var("ORION_SERVER_BIN")
        .unwrap_or_else(|_| env!("CARGO_BIN_EXE_orion-server").to_owned())
}

fn available_address() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("reserve loopback address");
    listener.local_addr().expect("reserved address")
}

fn write_secret_file(path: &std::path::Path, value: &str) {
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .expect("secret file");
    file.write_all(value.as_bytes()).expect("secret bytes");
}

fn health(address: SocketAddr) -> std::io::Result<String> {
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_millis(250))?;
    stream.set_read_timeout(Some(Duration::from_secs(1)))?;
    stream.set_write_timeout(Some(Duration::from_secs(1)))?;
    stream.write_all(b"GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response)
}

fn wait_healthy(child: &mut Child, address: SocketAddr) {
    for _ in 0..300 {
        if let Some(status) = child.try_wait().expect("poll production server") {
            panic!("production server exited before health: {status}");
        }
        if health(address).is_ok_and(|response| response.starts_with("HTTP/1.1 200")) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("production server did not become healthy");
}

fn run_health_check(address: SocketAddr) -> Output {
    Command::new(server_binary())
        .arg("health-check")
        .env_clear()
        .env("ORION_LISTEN", address.to_string())
        .output()
        .expect("run built-in health check")
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd44_builtin_health_check_succeeds_then_fails_closed() {
    let session = InfraSession::from_env().expect("test infra");
    let address = available_address();
    let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/test-infra")
        .join(session.run_id())
        .join("secrets");
    std::fs::create_dir_all(&directory).expect("secret directory");
    let database_url = session
        .postgres_connect_url()
        .expect("postgres URL")
        .as_url();
    let jwt_secret = session.jwt_hmac_secret().to_owned();
    let access_key = session.s3_access_key_id().expect("S3 access key");
    let secret_key = session.s3_secret_access_key().expect("S3 secret");
    for (name, value) in [
        ("database-url", &database_url),
        ("jwt-hmac", &jwt_secret),
        ("s3-access-key", &access_key),
        ("s3-secret-key", &secret_key),
    ] {
        write_secret_file(&directory.join(name), value);
    }
    let config = HashMap::from([
        ("ORION_LISTEN".to_owned(), address.to_string()),
        (
            "ORION_DATABASE_URL_FILE".to_owned(),
            directory
                .join("database-url")
                .to_string_lossy()
                .into_owned(),
        ),
        (
            "ORION_JWT_HMAC_SECRET_FILE".to_owned(),
            directory.join("jwt-hmac").to_string_lossy().into_owned(),
        ),
        (
            "ORION_JWT_ISSUER".to_owned(),
            "https://orion.staging.test/issuer".to_owned(),
        ),
        (
            "ORION_JWT_AUDIENCE".to_owned(),
            "orion.v1.staging.server".to_owned(),
        ),
        (
            "ORION_JWT_CURRENT_KEY_ID".to_owned(),
            "staging-current".to_owned(),
        ),
        (
            "ORION_S3_ENDPOINT".to_owned(),
            session.rustfs_endpoint().expect("RustFS endpoint"),
        ),
        ("ORION_S3_BUCKET".to_owned(), session.s3_bucket().to_owned()),
        (
            "ORION_S3_ACCESS_KEY_ID_FILE".to_owned(),
            directory
                .join("s3-access-key")
                .to_string_lossy()
                .into_owned(),
        ),
        (
            "ORION_S3_SECRET_ACCESS_KEY_FILE".to_owned(),
            directory
                .join("s3-secret-key")
                .to_string_lossy()
                .into_owned(),
        ),
    ]);
    let store = orion_logs::AwsS3Store::new(orion_logs::AwsS3Config {
        endpoint: session.rustfs_endpoint().expect("RustFS endpoint"),
        bucket: session.s3_bucket().to_owned(),
        access_key_id: access_key.clone(),
        secret: secret_key.clone(),
    })
    .expect("object store");
    orion_logs::ObjectStore::put_if_absent(
        &store,
        orion_logs::READINESS_SENTINEL_KEY,
        b"orion2 readiness\n",
    )
    .await
    .expect("readiness sentinel");
    let mut server = TestProcess(
        Command::new(server_binary())
            .env_clear()
            .envs(config)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("production server"),
    );
    wait_healthy(&mut server.0, address);
    let success = run_health_check(address);
    assert!(success.status.success());
    assert!(success.stdout.is_empty() && success.stderr.is_empty());

    let signaled = Command::new("kill")
        .arg("-TERM")
        .arg(server.0.id().to_string())
        .status()
        .expect("stop production server");
    assert!(signaled.success());
    assert!(server.0.wait().expect("server exit").success());
    let rejected = run_health_check(address);
    assert!(!rejected.status.success());
    let diagnostics = format!(
        "{}{}",
        String::from_utf8_lossy(&rejected.stdout),
        String::from_utf8_lossy(&rejected.stderr)
    );
    assert_eq!(diagnostics, "health check failed\n");
    assert!(!diagnostics.contains(&address.to_string()));
    for secret in [database_url, jwt_secret, access_key, secret_key] {
        assert!(!diagnostics.contains(&secret));
    }
    let source = include_str!("../src/main.rs");
    assert!(!source.contains("Command::new(\"curl\")"));
    assert!(!source.contains("Command::new(\"wget\")"));
}
