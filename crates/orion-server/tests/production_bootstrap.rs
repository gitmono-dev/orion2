use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

use orion_server::AppState;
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

fn process_config(session: &InfraSession) -> HashMap<String, String> {
    HashMap::from([
        (
            "ORION_DATABASE_URL".to_owned(),
            session
                .postgres_connect_url()
                .expect("postgres URL")
                .as_url(),
        ),
        (
            "ORION_JWT_HMAC_SECRET".to_owned(),
            session.jwt_hmac_secret().to_owned(),
        ),
        (
            "ORION_S3_ENDPOINT".to_owned(),
            session.rustfs_endpoint().expect("RustFS endpoint"),
        ),
        ("ORION_S3_BUCKET".to_owned(), session.s3_bucket().to_owned()),
        (
            "ORION_S3_ACCESS_KEY_ID".to_owned(),
            session.s3_access_key_id().expect("S3 access key"),
        ),
        (
            "ORION_S3_SECRET_ACCESS_KEY".to_owned(),
            session.s3_secret_access_key().expect("S3 secret"),
        ),
    ])
}

fn available_address() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("reserve loopback address");
    listener.local_addr().expect("reserved address")
}

fn spawn_server(config: &HashMap<String, String>) -> TestProcess {
    let mut command = Command::new(server_binary());
    command
        .env_clear()
        .envs(config)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    TestProcess(command.spawn().expect("spawn production server"))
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

fn wait_healthy(child: &mut Child, address: SocketAddr) -> String {
    for _ in 0..100 {
        if let Some(status) = child.try_wait().expect("poll production server") {
            panic!("production server exited before health: {status}");
        }
        if let Ok(response) = health(address)
            && response.starts_with("HTTP/1.1 200")
        {
            return response;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("production server did not become healthy");
}

fn wait_output(mut process: TestProcess) -> Output {
    for _ in 0..100 {
        if process.0.try_wait().expect("poll failed process").is_some() {
            let status = process.0.wait().expect("failed process status");
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            if let Some(mut pipe) = process.0.stdout.take() {
                pipe.read_to_end(&mut stdout).expect("stdout");
            }
            if let Some(mut pipe) = process.0.stderr.take() {
                pipe.read_to_end(&mut stderr).expect("stderr");
            }
            return Output {
                status,
                stdout,
                stderr,
            };
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("configuration failure did not terminate the process");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd01_production_binary_serves_health_with_shared_configuration() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres URL")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("database pool");
    orion_db::migrate(&pool).await.expect("test schema");
    pool.close().await;

    let address = available_address();
    let mut config = process_config(&session);
    config.insert("ORION_LISTEN".to_owned(), address.to_string());
    let loaded = orion_server::load_config(|name| config.get(name).cloned()).expect("config");
    let state = AppState::from_config(&loaded)
        .await
        .expect("production state");
    let snapshot = state.production_snapshot();
    assert_eq!(snapshot.database_max_connections, 10);
    assert_eq!(
        snapshot.jwt_hmac_secret_bytes,
        session.jwt_hmac_secret().len()
    );
    assert_eq!(snapshot.object_store, "AwsS3");

    let mut process = spawn_server(&config);
    let response = wait_healthy(&mut process.0, address);
    let body = response.split_once("\r\n\r\n").expect("health body").1;
    let health: serde_json::Value = serde_json::from_str(body).expect("health JSON");
    assert_eq!(health["namespace"], "orion.v1");
    assert_eq!(health["status"], "ok");
}

#[test]
#[ignore = "requires test infrastructure"]
fn prd01_missing_required_configuration_does_not_bind() {
    let session = InfraSession::from_env().expect("test infra");
    let address = available_address();
    let mut config = process_config(&session);
    config.insert("ORION_LISTEN".to_owned(), address.to_string());
    config.remove("ORION_JWT_HMAC_SECRET");
    let process = spawn_server(&config);
    let output = wait_output(process);
    assert!(!output.status.success());
    assert!(TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_err());
}

#[test]
#[ignore = "requires test infrastructure"]
fn prd01_configuration_errors_do_not_expose_secrets() {
    let session = InfraSession::from_env().expect("test infra");
    let address = available_address();
    let jwt_canary = "prd01-jwt-canary-012345678901234567890";
    let s3_canary = "prd01-s3-canary";
    let mut config = process_config(&session);
    config.insert("ORION_LISTEN".to_owned(), address.to_string());
    config.insert("ORION_JWT_HMAC_SECRET".to_owned(), jwt_canary.to_owned());
    config.insert(
        "ORION_S3_ENDPOINT".to_owned(),
        "http://localhost:9000".to_owned(),
    );
    config.insert(
        "ORION_S3_SECRET_ACCESS_KEY".to_owned(),
        s3_canary.to_owned(),
    );
    let mut command = Command::new(server_binary());
    let process = command
        .env_clear()
        .envs(config)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rejected configuration");
    let output = wait_output(TestProcess(process));
    assert!(!output.status.success());
    let diagnostics = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let postgres_secret = session.postgres_password().expect("postgres secret");
    for canary in [&postgres_secret, jwt_canary, s3_canary] {
        assert!(!diagnostics.contains(canary));
    }
    assert!(TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_err());
}
