use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use orion_contracts::{ErrorEnvelope, JwtClaims, WsMessage};
use orion_db::{Clock, OrionDb, RandomIdGenerator, RegisterSession, SubmitTask, SystemClock};
use orion_server::AppState;
use orion_test_support::{InfraSession, encode_test_jwt, postgres_connect_url};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

static PROCESS_DB_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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

fn process_config(session: &InfraSession) -> HashMap<String, String> {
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
    HashMap::from([
        ("ORION_DATABASE_URL".to_owned(), database_url.clone()),
        (
            "ORION_DATABASE_URL_FILE".to_owned(),
            directory
                .join("database-url")
                .to_string_lossy()
                .into_owned(),
        ),
        ("ORION_JWT_HMAC_SECRET".to_owned(), jwt_secret.clone()),
        (
            "ORION_JWT_HMAC_SECRET_FILE".to_owned(),
            directory.join("jwt-hmac").to_string_lossy().into_owned(),
        ),
        (
            "ORION_S3_ENDPOINT".to_owned(),
            session.rustfs_endpoint().expect("RustFS endpoint"),
        ),
        ("ORION_S3_BUCKET".to_owned(), session.s3_bucket().to_owned()),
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
        ("ORION_S3_ACCESS_KEY_ID".to_owned(), access_key.clone()),
        (
            "ORION_S3_ACCESS_KEY_ID_FILE".to_owned(),
            directory
                .join("s3-access-key")
                .to_string_lossy()
                .into_owned(),
        ),
        ("ORION_S3_SECRET_ACCESS_KEY".to_owned(), secret_key.clone()),
        (
            "ORION_S3_SECRET_ACCESS_KEY_FILE".to_owned(),
            directory
                .join("s3-secret-key")
                .to_string_lossy()
                .into_owned(),
        ),
    ])
}

fn child_config(config: &HashMap<String, String>) -> HashMap<String, String> {
    let mut config = config.clone();
    for (name, file) in [
        ("ORION_DATABASE_URL", "ORION_DATABASE_URL_FILE"),
        ("ORION_JWT_HMAC_SECRET", "ORION_JWT_HMAC_SECRET_FILE"),
        ("ORION_S3_ACCESS_KEY_ID", "ORION_S3_ACCESS_KEY_ID_FILE"),
        (
            "ORION_S3_SECRET_ACCESS_KEY",
            "ORION_S3_SECRET_ACCESS_KEY_FILE",
        ),
    ] {
        if let (Some(secret), Some(path)) = (config.get(name), config.get(file)) {
            write_secret_file(std::path::Path::new(path), secret);
        }
        config.remove(name);
    }
    config
}

fn available_address() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("reserve loopback address");
    listener.local_addr().expect("reserved address")
}

fn spawn_server(config: &HashMap<String, String>) -> TestProcess {
    let mut command = Command::new(server_binary());
    command
        .env_clear()
        .envs(child_config(config))
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    TestProcess(command.spawn().expect("spawn production server"))
}

fn spawn_server_with_diagnostics(config: &HashMap<String, String>) -> TestProcess {
    let mut command = Command::new(server_binary());
    command
        .env_clear()
        .envs(child_config(config))
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    TestProcess(command.spawn().expect("spawn production server"))
}

fn send_signal(process: &TestProcess, signal: &str) {
    let status = Command::new("kill")
        .arg(signal)
        .arg(process.0.id().to_string())
        .status()
        .expect("send process signal");
    assert!(status.success());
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

async fn async_get(address: SocketAddr, path: &str) -> std::io::Result<String> {
    let mut stream = tokio::net::TcpStream::connect(address).await?;
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await?;
    let mut response = String::new();
    stream.read_to_string(&mut response).await?;
    Ok(response)
}

async fn async_health(address: SocketAddr) -> std::io::Result<String> {
    async_get(address, "/v1/health").await
}

fn wait_healthy(child: &mut Child, address: SocketAddr) -> String {
    for _ in 0..300 {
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

async fn wait_healthy_async(child: &mut Child, address: SocketAddr) -> String {
    for _ in 0..300 {
        if let Some(status) = child.try_wait().expect("poll production server") {
            panic!("production server exited before health: {status}");
        }
        if let Ok(Ok(response)) =
            tokio::time::timeout(Duration::from_millis(250), async_health(address)).await
            && response.starts_with("HTTP/1.1 200")
        {
            return response;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("production server did not become healthy");
}

fn wait_output(mut process: TestProcess) -> Output {
    for _ in 0..400 {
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

async fn wait_output_async(process: TestProcess) -> Output {
    tokio::task::spawn_blocking(|| wait_output(process))
        .await
        .expect("wait output task")
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd01_production_binary_serves_health_with_shared_configuration() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let address = available_address();
    let mut config = isolated_config(&session).await;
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

    seed_readiness(&config).await;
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
    config.remove("ORION_JWT_HMAC_SECRET_FILE");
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
        .envs(child_config(&config))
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

async fn isolated_config(session: &InfraSession) -> HashMap<String, String> {
    let config = process_config(session);
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("isolated database");
    sqlx::raw_sql("DROP SCHEMA public CASCADE; CREATE SCHEMA public")
        .execute(&pool)
        .await
        .expect("reset this RUN_ID schema");
    pool.close().await;
    config
}

fn config_store(config: &HashMap<String, String>) -> orion_logs::AwsS3Store {
    orion_logs::AwsS3Store::new(orion_logs::AwsS3Config {
        endpoint: config["ORION_S3_ENDPOINT"].clone(),
        bucket: config["ORION_S3_BUCKET"].clone(),
        access_key_id: config["ORION_S3_ACCESS_KEY_ID"].clone(),
        secret: config["ORION_S3_SECRET_ACCESS_KEY"].clone(),
    })
    .expect("fixture object store")
}

async fn seed_readiness(config: &HashMap<String, String>) {
    orion_logs::ObjectStore::put_if_absent(
        &config_store(config),
        orion_logs::READINESS_SENTINEL_KEY,
        b"orion2 readiness\n",
    )
    .await
    .expect("readiness sentinel");
}

async fn spawn_at(config: &HashMap<String, String>) -> (TestProcess, SocketAddr) {
    seed_readiness(config).await;
    let address = available_address();
    let mut config = config.clone();
    config.insert("ORION_LISTEN".to_owned(), address.to_string());
    (spawn_server(&config), address)
}

// Keep the expected schema independent of the migrator under test.
const CURRENT_SCHEMA_VERSION: i64 = 6;

async fn schema_version(config: &HashMap<String, String>) -> i64 {
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("schema inspection pool");
    let version = sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations")
        .fetch_one(&pool)
        .await
        .expect("schema version");
    pool.close().await;
    version
}

async fn wait_for_migration(config: &HashMap<String, String>) -> bool {
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("migration inspection pool");
    for _ in 0..100 {
        let version =
            sqlx::query_scalar::<_, Option<i64>>("SELECT max(version) FROM _sqlx_migrations")
                .fetch_one(&pool)
                .await
                .ok()
                .flatten();
        if version == Some(CURRENT_SCHEMA_VERSION) {
            pool.close().await;
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    pool.close().await;
    false
}

async fn wait_for_migration_lock(config: &HashMap<String, String>) -> bool {
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("migration lock inspection pool");
    for _ in 0..100 {
        let waiting = sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM pg_locks
             WHERE relation = '_sqlx_migrations'::regclass AND NOT granted",
        )
        .fetch_one(&pool)
        .await
        .expect("migration lock waiters");
        if waiting > 0 {
            pool.close().await;
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    pool.close().await;
    false
}

async fn environment_count(config: &HashMap<String, String>) -> i64 {
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("data inspection pool");
    let count = sqlx::query_scalar("SELECT count(*) FROM environments")
        .fetch_one(&pool)
        .await
        .expect("preserved environment rows");
    pool.close().await;
    count
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd02_empty_database_migrates_before_accepting_health() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let config = isolated_config(&session).await;
    let (mut process, address) = spawn_at(&config).await;
    let response = wait_healthy(&mut process.0, address);
    assert!(response.starts_with("HTTP/1.1 200"));
    assert_eq!(schema_version(&config).await, CURRENT_SCHEMA_VERSION);
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("database identity pool");
    let database: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&pool)
        .await
        .expect("configured database");
    assert_eq!(database, session.postgres_database());
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd02_existing_schema_upgrades_before_accepting_health() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let config = isolated_config(&session).await;
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("version-one database");
    sqlx::raw_sql(include_str!("../../orion-db/migrations/0001_schema_v1.sql"))
        .execute(&pool)
        .await
        .expect("seed version-one schema");
    sqlx::query(
        "CREATE TABLE _sqlx_migrations (
         version BIGINT PRIMARY KEY,
         description TEXT NOT NULL,
         installed_on TIMESTAMPTZ NOT NULL DEFAULT now(),
         success BOOLEAN NOT NULL,
         checksum BYTEA NOT NULL,
         execution_time BIGINT NOT NULL
         )",
    )
    .execute(&pool)
    .await
    .expect("migration history table");
    let migrator = sqlx::migrate!("../orion-db/migrations");
    let first = migrator
        .migrations
        .first()
        .expect("first migration metadata");
    sqlx::query(
        "INSERT INTO _sqlx_migrations
         (version, description, success, checksum, execution_time)
         VALUES ($1, $2, true, $3, 0)",
    )
    .bind(first.version)
    .bind(first.description.as_ref())
    .bind(first.checksum.as_ref())
    .execute(&pool)
    .await
    .expect("record applied version one");
    pool.close().await;

    let (mut process, address) = spawn_at(&config).await;
    let response = wait_healthy(&mut process.0, address);
    assert!(response.starts_with("HTTP/1.1 200"));
    assert_eq!(schema_version(&config).await, CURRENT_SCHEMA_VERSION);
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("protocol inspection pool");
    let protocol_columns: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns
         WHERE table_schema = 'public' AND table_name = 'worker_sessions'
           AND column_name = 'protocol'",
    )
    .fetch_one(&pool)
    .await
    .expect("forward protocol column");
    assert_eq!(protocol_columns, 1);
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd02_migration_failure_never_binds_and_preserves_data() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let config = isolated_config(&session).await;
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("migration fixture pool");
    orion_db::migrate(&pool).await.expect("fixture migration");
    sqlx::query(
        "INSERT INTO environments (environment_id, created_at) VALUES ('env-prd02-failure', now())",
    )
    .execute(&pool)
    .await
    .expect("preserved row");
    sqlx::query(
        "INSERT INTO _sqlx_migrations
         (version, description, success, checksum, execution_time)
         VALUES ($1, 'future', true, decode('', 'hex'), 0)",
    )
    .bind(i64::MAX)
    .execute(&pool)
    .await
    .expect("unsupported future migration");
    pool.close().await;

    let (process, address) = spawn_at(&config).await;
    let output = wait_output(process);
    assert!(!output.status.success());
    assert!(TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_err());
    assert_eq!(environment_count(&config).await, 1);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd02_migration_timeout_never_binds_and_preserves_data() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = isolated_config(&session).await;
    config.insert("ORION_LISTEN".to_owned(), available_address().to_string());
    let loaded = orion_server::load_config(|name| config.get(name).cloned()).expect("config");
    assert_eq!(
        loaded.migration_timeout(),
        orion_server::ServerConfig::MIGRATION_TIMEOUT_DEFAULT
    );
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("migration timeout pool");
    orion_db::migrate(&pool).await.expect("fixture migration");
    sqlx::query(
        "INSERT INTO environments (environment_id, created_at) VALUES ('env-prd02-timeout', now())",
    )
    .execute(&pool)
    .await
    .expect("preserved row");
    let mut migration_block = pool.begin().await.expect("migration lock transaction");
    sqlx::query("LOCK TABLE _sqlx_migrations IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *migration_block)
        .await
        .expect("hold migration lock");

    config.insert("ORION_MIGRATION_TIMEOUT_SECONDS".to_owned(), "1".to_owned());
    let loaded = orion_server::load_config(|name| config.get(name).cloned()).expect("config");
    assert_eq!(loaded.migration_timeout(), Duration::from_secs(1));
    let (process, address) = spawn_at(&config).await;
    std::thread::sleep(Duration::from_millis(100));
    assert!(TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_err());
    let output = wait_output(process);
    assert!(!output.status.success());
    assert!(TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_err());
    drop(migration_block);
    assert_eq!(environment_count(&config).await, 1);
    pool.close().await;
}

fn unique_id(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    format!("{prefix}-{nanos}")
}

fn claims(
    issuer: &str,
    audience: &str,
    environment_id: &str,
    subject: &str,
    scope: &str,
) -> JwtClaims {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_secs() as i64;
    JwtClaims {
        iss: issuer.to_owned(),
        aud: vec![audience.to_owned()],
        sub: subject.to_owned(),
        environment_id: environment_id.to_owned(),
        scope: scope.to_owned(),
        exp: now + 60,
        nbf: now,
        jti: unique_id("jti-prd21"),
    }
}

async fn connect_worker_with_id(
    session: &InfraSession,
    address: SocketAddr,
    environment_id: &str,
    worker_id: &str,
) -> WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    let claims = claims(
        "https://orion.staging.test/issuer",
        "orion.v1.staging.server",
        environment_id,
        worker_id,
        "runner.connect",
    );
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("worker token");
    let mut request = format!("ws://{address}/v1/workers")
        .into_client_request()
        .expect("worker request");
    request.headers_mut().insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {token}")).expect("authorization"),
    );
    request.headers_mut().insert(
        "x-request-id",
        HeaderValue::from_str(&unique_id("req-prd21")).expect("request ID"),
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(request)
        .await
        .expect("worker websocket");
    let register = WsMessage::Register {
        namespace: "orion.v1".to_owned(),
        version: 1,
        worker_id: worker_id.to_owned(),
        hostname: "worker-host01".to_owned(),
        environment_id: environment_id.to_owned(),
    };
    socket
        .send(Message::Text(
            serde_json::to_string(&register)
                .expect("register JSON")
                .into(),
        ))
        .await
        .expect("register worker");
    socket
}

async fn open_worker_with_id(
    session: &InfraSession,
    address: SocketAddr,
    environment_id: &str,
    worker_id: &str,
) -> (
    WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    String,
    String,
    String,
) {
    let mut socket = connect_worker_with_id(session, address, environment_id, worker_id).await;
    let frame = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .expect("dispatch timeout")
        .expect("dispatch connection closed")
        .expect("dispatch frame");
    let Message::Text(text) = frame else {
        panic!("expected dispatched task");
    };
    let value = serde_json::from_str(&text).expect("dispatch JSON");
    let Ok(WsMessage::Task {
        task_id,
        attempt_id,
        lease_id,
        ..
    }) = orion_contracts::decode_ws_message(&value)
    else {
        panic!("expected task message");
    };
    (socket, task_id, attempt_id, lease_id)
}

async fn open_worker(
    session: &InfraSession,
    address: SocketAddr,
    environment_id: &str,
) -> (
    WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    String,
    String,
    String,
) {
    open_worker_with_id(session, address, environment_id, "worker01").await
}

/// Services an idle worker connection as a real worker does, until the server closes it.
///
/// The server sends a protocol Ping every five seconds. If nothing reads the socket, those
/// Pings queue up ahead of the close, so the next frame depends on how long the fixture
/// setup took. Any business frame here is unexpected and fails the returned task.
fn service_idle_worker(
    mut worker: WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(Ok(frame)) = worker.next().await {
            match frame {
                Message::Ping(_) | Message::Pong(_) => {}
                Message::Close(_) => return,
                frame => panic!("unexpected frame for an idle worker: {frame:?}"),
            }
        }
    })
}

async fn open_sse(
    session: &InfraSession,
    address: SocketAddr,
    environment_id: &str,
    attempt_id: &str,
) -> (tokio::net::TcpStream, Vec<u8>) {
    open_sse_after(session, address, environment_id, attempt_id, None).await
}

async fn open_sse_after(
    session: &InfraSession,
    address: SocketAddr,
    environment_id: &str,
    attempt_id: &str,
    after: Option<u64>,
) -> (tokio::net::TcpStream, Vec<u8>) {
    let claims = claims(
        "https://orion.staging.test/issuer",
        "orion.v1.staging.server",
        environment_id,
        "service01",
        "log.read",
    );
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("SSE token");
    let mut stream = tokio::net::TcpStream::connect(address)
        .await
        .expect("SSE connection");
    let path = after
        .map(|value| format!("?after={value}"))
        .unwrap_or_default();
    let request = format!(
        "GET /v1/attempts/{attempt_id}/logs{path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nAuthorization: Bearer {token}\r\nX-Request-Id: {}\r\n\r\n",
        unique_id("req-prd21-sse")
    );
    stream
        .write_all(request.as_bytes())
        .await
        .expect("SSE request");
    let mut response = Vec::new();
    let mut buffer = [0_u8; 1024];
    while !response.windows(4).any(|window| window == b"\r\n\r\n") {
        // The first history page is up to 100 object reads, made before the headers are sent.
        let read = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut buffer))
            .await
            .expect("SSE headers timeout")
            .expect("SSE headers");
        assert!(read > 0, "SSE closed before headers");
        response.extend_from_slice(&buffer[..read]);
        assert!(
            response.len() <= 8192,
            "SSE headers exceeded the fixture bound"
        );
    }
    assert!(response.starts_with(b"HTTP/1.1 200"));
    let body_start = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("complete headers")
        + 4;
    let body = response.split_off(body_start);
    (stream, body)
}

fn decoded_sse(body: &[u8]) -> Vec<orion_contracts::SseEvent> {
    std::str::from_utf8(body)
        .expect("SSE UTF-8")
        .split("\n\n")
        .filter(|frame| frame.contains("event: "))
        .map(|frame| {
            let data = frame
                .lines()
                .find_map(|line| line.strip_prefix("data: "))
                .expect("SSE data");
            let value = serde_json::from_str(data).expect("SSE JSON");
            orion_contracts::decode_sse_event(&value).expect("valid SSE event")
        })
        .collect()
}

type GatedSse = (
    tokio::net::TcpStream,
    Vec<u8>,
    tokio::sync::watch::Sender<bool>,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
    tokio::task::JoinHandle<()>,
);

type GatedProxy = (
    SocketAddr,
    tokio::sync::watch::Sender<bool>,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
    tokio::task::JoinHandle<()>,
);

async fn start_gated_proxy(upstream: SocketAddr) -> GatedProxy {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("stream proxy listener");
    let proxy = listener.local_addr().expect("stream proxy address");
    let (resume, mut resume_rx) = tokio::sync::watch::channel(false);
    let paused = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let proxy_paused = paused.clone();
    let task = tokio::spawn(async move {
        let Ok((client, _)) = listener.accept().await else {
            return;
        };
        let Ok(upstream) = tokio::net::TcpStream::connect(upstream).await else {
            return;
        };
        let (mut client_read, mut client_write) = client.into_split();
        let (mut upstream_read, mut upstream_write) = upstream.into_split();
        let request = tokio::spawn(async move {
            let _ = tokio::io::copy(&mut client_read, &mut upstream_write).await;
        });
        let mut headers = Vec::new();
        let mut buffer = [0_u8; 1024];
        while let Ok(read) = upstream_read.read(&mut buffer).await {
            if read == 0 {
                break;
            }
            if client_write.write_all(&buffer[..read]).await.is_err() {
                break;
            }
            headers.extend_from_slice(&buffer[..read]);
            if headers.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        proxy_paused.store(true, std::sync::atomic::Ordering::SeqCst);
        if !*resume_rx.borrow() {
            let _ = resume_rx.changed().await;
        }
        let _ = tokio::io::copy(&mut upstream_read, &mut client_write).await;
        request.abort();
    });
    (proxy, resume, paused, task)
}

async fn open_gated_sse(
    session: &InfraSession,
    upstream: SocketAddr,
    environment_id: &str,
    attempt_id: &str,
) -> GatedSse {
    let (proxy, resume, paused, task) = start_gated_proxy(upstream).await;
    let (stream, body) = open_sse(session, proxy, environment_id, attempt_id).await;
    (stream, body, resume, paused, task)
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd21_shared_cancellation_closes_all_runtime_resources() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = isolated_config(&session).await;
    config.insert("ORION_LISTEN".to_owned(), available_address().to_string());
    config.insert("ORION_SHUTDOWN_TIMEOUT_SECONDS".to_owned(), "1".to_owned());
    let loaded = orion_server::load_config(|name| config.get(name).cloned()).expect("config");
    let state = AppState::from_config(&loaded).await.expect("app state");
    state
        .migrate(Duration::from_secs(60))
        .await
        .expect("migrate");
    assert_eq!(state.shutdown().deadline(), Duration::from_secs(1));
    assert!(!state.database_is_closed());

    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("fixture pool");
    let db = OrionDb::new(pool.clone(), SystemClock, RandomIdGenerator);
    let environment_id = unique_id("env-prd21");
    let task = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.clone(),
            idempotency_key: unique_id("idem-prd21"),
            targets: vec!["//app:prd21".to_owned()],
            source: None,
            request_id: unique_id("req-prd21-task"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("task");
    sqlx::query(
        "INSERT INTO build_log_cursors
         (attempt_id, environment_id, status, updated_at)
         VALUES ($1, $2, 'pending', now())",
    )
    .bind(&task.attempt_id)
    .bind(&environment_id)
    .execute(&pool)
    .await
    .expect("log cursor");

    let address = available_address();
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .expect("listener");
    let shutdown = state.shutdown().clone();
    let server = tokio::spawn(orion_server::serve(listener, state.clone()));
    let mut healthy = None;
    for _ in 0..100 {
        if let Ok(Ok(response)) =
            tokio::time::timeout(Duration::from_millis(250), async_health(address)).await
        {
            healthy = Some(response);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        healthy
            .expect("server did not become healthy")
            .starts_with("HTTP/1.1 200")
    );
    let (worker, task_id, attempt_id, lease_id) =
        open_worker(&session, address, &environment_id).await;
    let worker = service_idle_worker(worker);
    assert_eq!(task_id, task.task_id);
    assert_eq!(attempt_id, task.attempt_id);
    let logs = orion_logs::LogService::new(
        OrionDb::new(pool.clone(), SystemClock, RandomIdGenerator),
        orion_logs::RetryingStore::new(
            orion_logs::AwsS3Store::new(orion_logs::AwsS3Config {
                endpoint: session.rustfs_endpoint().expect("RustFS"),
                bucket: session.s3_bucket().to_owned(),
                access_key_id: session.s3_access_key_id().expect("S3 access key"),
                secret: session.s3_secret_access_key().expect("S3 secret"),
            })
            .expect("S3 store"),
        ),
    );
    for sequence in 1..=128 {
        logs.append_chunk(orion_logs::AppendChunk {
            environment_id: environment_id.clone(),
            attempt_id: attempt_id.clone(),
            worker_id: "worker01".to_owned(),
            lease_id: lease_id.clone(),
            sequence,
            chunk: "x".repeat(16 * 1024),
            now: SystemClock.now(),
        })
        .await
        .expect("history chunk");
    }
    let (mut sse, _sse_initial_body, sse_resume, sse_paused, sse_proxy) =
        open_gated_sse(&session, address, &environment_id, &attempt_id).await;
    logs.finalize_logs(orion_logs::FinalizeLogs {
        environment_id: environment_id.clone(),
        attempt_id: attempt_id.clone(),
        worker_id: "worker01".to_owned(),
        lease_id: lease_id.clone(),
        now: SystemClock.now(),
    })
    .await
    .expect("finalized history");
    let (mut history_only, _history_initial_body, history_resume, history_paused, history_proxy) =
        open_gated_sse(&session, address, &environment_id, &attempt_id).await;
    assert!(sse_paused.load(std::sync::atomic::Ordering::SeqCst));
    assert!(history_paused.load(std::sync::atomic::Ordering::SeqCst));
    eprintln!("prd21 fixture: live and history-only streams are pending");
    assert!(!worker.is_finished(), "worker closed before cancellation");

    let cancel_started = tokio::time::Instant::now();
    shutdown.cancel();
    shutdown.cancel();
    // Expiring the lease any earlier would let a regular janitor tick process it first.
    sqlx::query(
        "UPDATE dispatch_leases SET expires_at = now() - interval '1 second' WHERE lease_id = $1",
    )
    .bind(&lease_id)
    .execute(&pool)
    .await
    .expect("expire lease after cancellation");
    let _ = sse_resume.send(true);
    let _ = history_resume.send(true);
    tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .expect("serve did not stop within the configured bound")
        .expect("serve task")
        .expect("serve result");
    assert!(cancel_started.elapsed() <= Duration::from_millis(1500));
    assert!(TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_err());
    tokio::time::timeout(Duration::from_secs(2), worker)
        .await
        .expect("worker did not close")
        .expect("idle worker");
    let mut remaining = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), sse.read_to_end(&mut remaining))
        .await
        .expect("SSE did not close")
        .expect("SSE read");
    let mut history_remaining = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(2),
        history_only.read_to_end(&mut history_remaining),
    )
    .await
    .expect("history-only SSE did not close")
    .expect("history-only SSE read");
    assert!(state.database_is_closed());
    sse_proxy.abort();
    let _ = sse_proxy.await;
    history_proxy.abort();
    let _ = history_proxy.await;

    tokio::time::sleep(Duration::from_millis(1200)).await;
    let status: String =
        sqlx::query_scalar("SELECT status FROM dispatch_leases WHERE lease_id = $1")
            .bind(&lease_id)
            .fetch_one(&pool)
            .await
            .expect("lease remains unprocessed");
    assert_eq!(status, "claimed");
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd25_history_pages_and_resume() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = isolated_config(&session).await;
    config.insert("ORION_LISTEN".to_owned(), available_address().to_string());
    let loaded = orion_server::load_config(|name| config.get(name).cloned()).expect("config");
    let state = AppState::from_config(&loaded).await.expect("app state");
    state
        .migrate(Duration::from_secs(60))
        .await
        .expect("migrate");
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("fixture pool");
    let db = OrionDb::new(pool.clone(), SystemClock, RandomIdGenerator);
    let environment_id = unique_id("env-prd25");
    let task = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.clone(),
            idempotency_key: unique_id("idem-prd25"),
            targets: vec!["//app:prd25".to_owned()],
            source: None,
            request_id: unique_id("req-prd25-task"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("task");
    sqlx::query(
        "INSERT INTO build_log_cursors
         (attempt_id, environment_id, status, updated_at)
         VALUES ($1, $2, 'pending', now())",
    )
    .bind(&task.attempt_id)
    .bind(&environment_id)
    .execute(&pool)
    .await
    .expect("log cursor");
    let address = available_address();
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .expect("listener");
    let shutdown = state.shutdown().clone();
    let server = tokio::spawn(orion_server::serve(listener, state.clone()));
    let (_worker, task_id, attempt_id, lease_id) =
        open_worker(&session, address, &environment_id).await;
    assert_eq!(task_id, task.task_id);
    assert_eq!(attempt_id, task.attempt_id);
    let logs = orion_logs::LogService::new(
        OrionDb::new(pool.clone(), SystemClock, RandomIdGenerator),
        orion_logs::RetryingStore::new(
            orion_logs::AwsS3Store::new(orion_logs::AwsS3Config {
                endpoint: session.rustfs_endpoint().expect("RustFS"),
                bucket: session.s3_bucket().to_owned(),
                access_key_id: session.s3_access_key_id().expect("S3 access key"),
                secret: session.s3_secret_access_key().expect("S3 secret"),
            })
            .expect("S3 store"),
        ),
    );
    for sequence in 1..=205 {
        logs.append_chunk(orion_logs::AppendChunk {
            environment_id: environment_id.clone(),
            attempt_id: attempt_id.clone(),
            worker_id: "worker01".to_owned(),
            lease_id: lease_id.clone(),
            sequence,
            chunk: "x".repeat(16),
            now: SystemClock.now(),
        })
        .await
        .expect("history chunk");
    }
    logs.finalize_logs(orion_logs::FinalizeLogs {
        environment_id: environment_id.clone(),
        attempt_id: attempt_id.clone(),
        worker_id: "worker01".to_owned(),
        lease_id: lease_id.clone(),
        now: SystemClock.now(),
    })
    .await
    .expect("finalized history");
    for (after, first_sequence) in [(None, 1), (Some(100), 101)] {
        let (mut stream, mut body) =
            open_sse_after(&session, address, &environment_id, &attempt_id, after).await;
        let mut remaining = Vec::new();
        let result =
            tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut remaining)).await;
        body.extend_from_slice(&remaining);
        if result.is_err() {
            let events = decoded_sse(&body);
            let current = db
                .get_log_cursor(&environment_id, &attempt_id)
                .await
                .expect("current cursor");
            panic!(
                "SSE did not end: after={after:?}, events={}, last={:?}, status={}, committed={}",
                events.len(),
                events.last(),
                current.status,
                current.latest_committed_sequence
            );
        }
        let events = decoded_sse(&body);
        let sequences: Vec<u64> = events
            .iter()
            .filter_map(|event| match event {
                orion_contracts::SseEvent::LogChunk { sequence, .. } => Some(*sequence),
                _ => None,
            })
            .collect();
        let expected: Vec<u64> = (first_sequence..=205).collect();
        assert_eq!(sequences, expected);
        assert!(matches!(
            events.last(),
            Some(orion_contracts::SseEvent::LogComplete { sequence: 205, .. })
        ));
    }
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("serve did not stop")
        .expect("serve task")
        .expect("serve result");
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd08_live_keepalive() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = isolated_config(&session).await;
    config.insert("ORION_LISTEN".to_owned(), available_address().to_string());
    let loaded = orion_server::load_config(|name| config.get(name).cloned()).expect("config");
    let state = AppState::from_config(&loaded).await.expect("app state");
    state
        .migrate(Duration::from_secs(60))
        .await
        .expect("migrate");
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("fixture pool");
    let db = OrionDb::new(pool.clone(), SystemClock, RandomIdGenerator);
    let environment_id = unique_id("env-prd08");
    let task = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.clone(),
            idempotency_key: unique_id("idem-prd08"),
            targets: vec!["//app:prd08".to_owned()],
            source: None,
            request_id: unique_id("req-prd08-task"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("task");
    sqlx::query(
        "INSERT INTO build_log_cursors
         (attempt_id, environment_id, status, updated_at)
         VALUES ($1, $2, 'pending', now())",
    )
    .bind(&task.attempt_id)
    .bind(&environment_id)
    .execute(&pool)
    .await
    .expect("log cursor");
    let address = available_address();
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .expect("listener");
    let shutdown = state.shutdown().clone();
    let server = tokio::spawn(orion_server::serve(listener, state.clone()));
    let (mut idle_stream, mut idle_body) =
        open_sse_after(&session, address, &environment_id, &task.attempt_id, None).await;
    let mut frame = [0_u8; 1024];
    let read = tokio::time::timeout(Duration::from_secs(7), idle_stream.read(&mut frame))
        .await
        .expect("keepalive SSE timeout")
        .expect("keepalive SSE read");
    assert!(read > 0, "keepalive closed the stream");
    idle_body.extend_from_slice(&frame[..read]);
    let idle_text = String::from_utf8(idle_body).expect("idle SSE UTF-8");
    assert!(idle_text.contains(": keepalive\n\n"));
    assert!(decoded_sse(idle_text.as_bytes()).is_empty());
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("serve did not stop")
        .expect("serve task")
        .expect("serve result");
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd55_disconnect_recovery() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = isolated_config(&session).await;
    config.insert("ORION_LISTEN".to_owned(), available_address().to_string());
    let loaded = orion_server::load_config(|name| config.get(name).cloned()).expect("config");
    let state = AppState::from_config(&loaded).await.expect("app state");
    state
        .migrate(Duration::from_secs(60))
        .await
        .expect("migrate");
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("fixture pool");
    let db = OrionDb::new(pool.clone(), SystemClock, RandomIdGenerator);
    let environment_id = unique_id("env-prd55");
    let task = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.clone(),
            idempotency_key: unique_id("idem-prd55"),
            targets: vec!["//app:prd55".to_owned()],
            source: None,
            request_id: unique_id("req-prd55-task"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("task");
    sqlx::query(
        "INSERT INTO build_log_cursors
         (attempt_id, environment_id, status, updated_at)
         VALUES ($1, $2, 'pending', now())",
    )
    .bind(&task.attempt_id)
    .bind(&environment_id)
    .execute(&pool)
    .await
    .expect("log cursor");
    let address = available_address();
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .expect("listener");
    let shutdown = state.shutdown().clone();
    let server = tokio::spawn(orion_server::serve(listener, state.clone()));
    let (disconnected, _) =
        open_sse_after(&session, address, &environment_id, &task.attempt_id, None).await;
    drop(disconnected);
    let (mut recovered_stream, mut recovered_body) =
        open_sse_after(&session, address, &environment_id, &task.attempt_id, None).await;
    let mut frame = [0_u8; 1024];
    let read = tokio::time::timeout(Duration::from_secs(7), recovered_stream.read(&mut frame))
        .await
        .expect("recovered SSE timeout")
        .expect("recovered SSE read");
    assert!(read > 0, "recovered stream closed");
    recovered_body.extend_from_slice(&frame[..read]);
    let recovered_text = String::from_utf8(recovered_body).expect("recovered SSE UTF-8");
    assert!(recovered_text.contains(": keepalive\n\n"));
    assert!(decoded_sse(recovered_text.as_bytes()).is_empty());
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("serve did not stop")
        .expect("serve task")
        .expect("serve result");
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd22_slow_client_disconnects_at_bounded_saturation() {
    const OUTBOUND_BOUND: usize = 256;

    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = isolated_config(&session).await;
    config.insert("ORION_LISTEN".to_owned(), available_address().to_string());
    let loaded = orion_server::load_config(|name| config.get(name).cloned()).expect("config");
    let state = AppState::from_config(&loaded).await.expect("app state");
    state
        .migrate(Duration::from_secs(60))
        .await
        .expect("migrate");
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("fixture pool");
    let db = OrionDb::new(pool.clone(), SystemClock, RandomIdGenerator);
    let environment_id = unique_id("env-prd22");
    let task = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.clone(),
            idempotency_key: unique_id("idem-prd22"),
            targets: vec!["//app:prd22-active".to_owned()],
            source: None,
            request_id: unique_id("req-prd22-active"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("active task");
    db.submit_task(SubmitTask {
        operation: Default::default(),
        environment_id: environment_id.clone(),
        idempotency_key: unique_id("idem-prd22"),
        targets: vec!["//app:prd22-pending".to_owned()],
        source: None,
        request_id: unique_id("req-prd22-pending"),
        actor: "service01".to_owned(),
    })
    .await
    .expect("pending task");
    sqlx::query(
        "INSERT INTO build_log_cursors
         (attempt_id, environment_id, status, updated_at)
         VALUES ($1, $2, 'pending', now())",
    )
    .bind(&task.attempt_id)
    .bind(&environment_id)
    .execute(&pool)
    .await
    .expect("log cursor");
    let address = available_address();
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .expect("listener");
    let shutdown = state.shutdown().clone();
    let server = tokio::spawn(orion_server::serve(listener, state.clone()));
    let (proxy, resume, paused, proxy_task) = start_gated_proxy(address).await;
    let mut worker = connect_worker_with_id(&session, proxy, &environment_id, "worker01").await;
    assert!(paused.load(std::sync::atomic::Ordering::SeqCst));
    let mut registered = 0;
    for _ in 0..50 {
        registered = sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM worker_sessions
             WHERE environment_id = $1 AND worker_id = 'worker01' AND status = 'connected'",
        )
        .bind(&environment_id)
        .fetch_one(&pool)
        .await
        .expect("registered session count");
        if registered == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(registered, 1, "worker did not register");
    let heartbeat = Message::Text(
        serde_json::to_string(&WsMessage::Heartbeat {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: "worker01".to_owned(),
        })
        .expect("heartbeat JSON")
        .into(),
    );
    for _ in 0..=OUTBOUND_BOUND {
        worker
            .send(heartbeat.clone())
            .await
            .expect("heartbeat write");
    }
    let mut connected: i64 = 1;
    for _ in 0..50 {
        connected = sqlx::query_scalar(
            "SELECT count(*) FROM worker_sessions
             WHERE environment_id = $1 AND worker_id = 'worker01' AND status = 'connected'",
        )
        .bind(&environment_id)
        .fetch_one(&pool)
        .await
        .expect("connected session count");
        if connected == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(connected, 0, "saturated worker was not disconnected");
    let pending: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM build_attempts
         WHERE environment_id = $1 AND status = 'pending'",
    )
    .bind(&environment_id)
    .fetch_one(&pool)
    .await
    .expect("pending attempt count");
    assert_eq!(pending, 1, "saturated dispatch claimed a lease");
    let attempts: i64 =
        sqlx::query_scalar("SELECT count(*) FROM build_attempts WHERE environment_id = $1")
            .bind(&environment_id)
            .fetch_one(&pool)
            .await
            .expect("attempt count");
    assert_eq!(attempts, 2);
    let _ = resume.send_replace(true);
    let closed = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(frame) = worker.next().await {
            if matches!(frame, Ok(Message::Close(_)) | Err(_)) {
                return true;
            }
        }
        true
    })
    .await
    .expect("worker close timeout");
    assert!(closed);
    proxy_task.abort();
    let _ = proxy_task.await;
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("serve did not stop")
        .expect("serve task")
        .expect("serve result");
    pool.close().await;
}

async fn spawn_readiness_router(
    state: AppState,
) -> (SocketAddr, tokio::task::JoinHandle<std::io::Result<()>>) {
    let address = available_address();
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .expect("readiness listener");
    let shutdown = state.shutdown().clone();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            orion_server::router(state).into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move { shutdown.cancelled().await })
        .await
    });
    (address, server)
}

async fn readiness(address: SocketAddr) -> (u16, orion_contracts::ReadyResponse) {
    let response = async_get(address, "/v1/ready")
        .await
        .expect("readiness response");
    let status = response
        .split_whitespace()
        .nth(1)
        .expect("readiness status")
        .parse()
        .expect("numeric readiness status");
    let body = serde_json::from_str(response.split_once("\r\n\r\n").expect("readiness body").1)
        .expect("readiness JSON");
    (status, body)
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd09_readiness_probes_fail_closed() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = isolated_config(&session).await;
    config.insert("ORION_LISTEN".to_owned(), available_address().to_string());
    seed_readiness(&config).await;
    let loaded = orion_server::load_config(|name| config.get(name).cloned()).expect("config");
    let state = AppState::from_config(&loaded).await.expect("app state");
    state
        .migrate(Duration::from_secs(60))
        .await
        .expect("migrate");
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("fixture pool");
    let db = OrionDb::new(pool.clone(), SystemClock, RandomIdGenerator);
    db.submit_task(SubmitTask {
        operation: Default::default(),
        environment_id: unique_id("env-prd09"),
        idempotency_key: unique_id("idem-prd09"),
        targets: vec!["//app:prd09".to_owned()],
        source: None,
        request_id: unique_id("req-prd09"),
        actor: "service01".to_owned(),
    })
    .await
    .expect("business fixture");
    state.mark_startup_ready();
    let (address, server) = spawn_readiness_router(state.clone()).await;
    assert_eq!(
        readiness(address).await,
        (200, orion_contracts::ReadyResponse::ready())
    );
    state.mark_startup_failed();
    assert_eq!(
        readiness(address).await,
        (503, orion_contracts::ReadyResponse::unavailable())
    );
    assert!(
        async_health(address)
            .await
            .expect("liveness after startup failure")
            .starts_with("HTTP/1.1 200")
    );
    state.mark_startup_ready();
    orion_logs::ObjectStore::delete(&config_store(&config), orion_logs::READINESS_SENTINEL_KEY)
        .await
        .expect("remove sentinel fixture");
    assert_eq!(
        readiness(address).await,
        (503, orion_contracts::ReadyResponse::unavailable())
    );
    assert!(
        async_health(address)
            .await
            .expect("liveness after sentinel failure")
            .starts_with("HTTP/1.1 200")
    );
    seed_readiness(&config).await;
    assert_eq!(
        readiness(address).await,
        (200, orion_contracts::ReadyResponse::ready())
    );
    let tasks: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks")
        .fetch_one(&pool)
        .await
        .expect("business task count");
    assert_eq!(tasks, 1);
    let sentinel =
        orion_logs::ObjectStore::get(&config_store(&config), orion_logs::READINESS_SENTINEL_KEY)
            .await
            .expect("sentinel content");
    assert_eq!(sentinel, b"orion2 readiness\n");
    server.abort();
    let _ = server.await;

    let proxy = start_fault_proxy(&session).await;
    let database_url = config["ORION_DATABASE_URL"].replacen(
        &format!(":{}", session.postgres_port()),
        &format!(":{}", proxy.address.port()),
        1,
    );
    config.insert("ORION_DATABASE_URL".to_owned(), database_url);
    let loaded = orion_server::load_config(|name| config.get(name).cloned()).expect("config");
    let state = AppState::from_config(&loaded).await.expect("app state");
    state.mark_startup_ready();
    let (address, server) = spawn_readiness_router(state).await;
    let _ = proxy.stall.send_replace(true);
    assert_eq!(
        readiness(address).await,
        (503, orion_contracts::ReadyResponse::unavailable())
    );
    assert!(
        async_health(address)
            .await
            .expect("liveness after database failure")
            .starts_with("HTTP/1.1 200")
    );
    server.abort();
    let _ = server.await;
    proxy.stop().await;
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd09_health_check_ready_uses_internal_readiness() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let config = lock_config(isolated_config(&session).await, &session, "readiness");
    let (mut process, address) = spawn_at(&config).await;
    wait_healthy(&mut process.0, address);
    let output = Command::new(server_binary())
        .args(["health-check", "--ready"])
        .env_clear()
        .env("ORION_LISTEN", address.to_string())
        .output()
        .expect("run readiness health check");
    assert!(output.status.success());
    drop(process);
    wait_lock_count(&config, 0).await;
}

async fn wait_worker_connection(pool: &sqlx::PgPool, environment_id: &str, expected: i64) {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let connected = sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM worker_sessions
                 WHERE environment_id = $1 AND worker_id = 'worker01' AND status = 'connected'",
            )
            .bind(environment_id)
            .fetch_one(pool)
            .await
            .expect("connected session count");
            if connected == expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("worker connection state timeout");
}

async fn wait_lease(
    pool: &sqlx::PgPool,
    environment_id: &str,
    attempt_id: &str,
) -> (String, String) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let lease = sqlx::query_as::<_, (String, String)>(
                "SELECT status, expires_at::text FROM dispatch_leases
                 WHERE environment_id = $1 AND attempt_id = $2",
            )
            .bind(environment_id)
            .bind(attempt_id)
            .fetch_optional(pool)
            .await
            .expect("lease state");
            if let Some(lease) = lease {
                return lease;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("lease creation timeout")
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd56_reconnect_after_session_cleanup_database_failure() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = isolated_config(&session).await;
    config.insert("ORION_LISTEN".to_owned(), available_address().to_string());
    let loaded = orion_server::load_config(|name| config.get(name).cloned()).expect("config");
    let state = AppState::from_config(&loaded).await.expect("app state");
    state
        .migrate(Duration::from_secs(60))
        .await
        .expect("migrate");
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("fixture pool");
    let db = OrionDb::new(pool.clone(), SystemClock, RandomIdGenerator);
    let environment_id = unique_id("env-prd56-cleanup");
    let task = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.clone(),
            idempotency_key: unique_id("idem-prd56-cleanup"),
            targets: vec!["//app:cleanup".to_owned()],
            source: None,
            request_id: unique_id("req-prd56-cleanup"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("task");
    let address = available_address();
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .expect("listener");
    let shutdown = state.shutdown().clone();
    let server = tokio::spawn(orion_server::serve(listener, state.clone()));
    let (mut worker, task_id, attempt_id, lease_id) =
        open_worker(&session, address, &environment_id).await;
    assert_eq!(task_id, task.task_id);
    assert_eq!(attempt_id, task.attempt_id);
    let original_session: String = sqlx::query_scalar(
        "SELECT session_id FROM worker_sessions
         WHERE environment_id = $1 AND worker_id = 'worker01' AND status = 'connected'",
    )
    .bind(&environment_id)
    .fetch_one(&pool)
    .await
    .expect("original session");

    let mut duplicate =
        connect_worker_with_id(&session, address, &environment_id, "worker01").await;
    let rejection = tokio::time::timeout(Duration::from_secs(5), duplicate.next())
        .await
        .expect("duplicate registration timeout")
        .expect("duplicate connection closed")
        .expect("duplicate registration response");
    assert!(matches!(rejection, Message::Text(code) if code == ErrorEnvelope::CONFLICT));
    drop(duplicate);

    sqlx::raw_sql(
        "CREATE SEQUENCE cleanup_failure_attempts;
         CREATE FUNCTION fail_session_cleanup() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             PERFORM nextval('cleanup_failure_attempts');
             RAISE EXCEPTION 'injected session cleanup failure';
         END $$;
         CREATE TRIGGER fail_session_cleanup BEFORE UPDATE OF status ON worker_sessions
         FOR EACH ROW WHEN (OLD.status = 'connected' AND NEW.status = 'disconnected')
         EXECUTE FUNCTION fail_session_cleanup();",
    )
    .execute(&pool)
    .await
    .expect("install isolated cleanup fault");
    worker.close(None).await.expect("close original worker");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let attempted: bool =
                sqlx::query_scalar("SELECT is_called FROM cleanup_failure_attempts")
                    .fetch_one(&pool)
                    .await
                    .expect("cleanup fault marker");
            if attempted {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("disconnect cleanup was not attempted");
    let stale_status: String =
        sqlx::query_scalar("SELECT status FROM worker_sessions WHERE session_id = $1")
            .bind(&original_session)
            .fetch_one(&pool)
            .await
            .expect("old session after injected fault");
    assert_eq!(stale_status, "connected");

    let mut during_fault =
        connect_worker_with_id(&session, address, &environment_id, "worker01").await;
    let rejection = tokio::time::timeout(Duration::from_secs(5), during_fault.next())
        .await
        .expect("registration during fault timeout")
        .expect("registration during fault closed")
        .expect("registration during fault response");
    assert!(
        matches!(rejection, Message::Text(code) if code == ErrorEnvelope::CONFLICT || code == ErrorEnvelope::UNAVAILABLE)
    );
    drop(during_fault);
    sqlx::raw_sql(
        "DROP TRIGGER fail_session_cleanup ON worker_sessions;
         DROP FUNCTION fail_session_cleanup();
         DROP SEQUENCE cleanup_failure_attempts;",
    )
    .execute(&pool)
    .await
    .expect("remove isolated cleanup fault");

    let mut recovered =
        connect_worker_with_id(&session, address, &environment_id, "worker01").await;
    let frame = tokio::time::timeout(Duration::from_secs(5), recovered.next())
        .await
        .expect("reconnect after recovery timeout")
        .expect("reconnect after recovery closed")
        .expect("reconnect after recovery response");
    let Message::Text(text) = frame else {
        panic!("reconnect after recovery did not return a task");
    };
    assert_ne!(
        text,
        ErrorEnvelope::CONFLICT,
        "stale session blocked reconnect after database recovery"
    );
    let value = serde_json::from_str(&text).expect("recovered assignment JSON");
    let Ok(WsMessage::Task {
        task_id: recovered_task,
        attempt_id: recovered_attempt,
        lease_id: recovered_lease,
        ..
    }) = orion_contracts::decode_ws_message(&value)
    else {
        panic!("reconnect after recovery did not return an assignment");
    };
    assert_eq!(
        (recovered_task, recovered_attempt, recovered_lease),
        (task_id, attempt_id.clone(), lease_id.clone())
    );
    let old_status: String =
        sqlx::query_scalar("SELECT status FROM worker_sessions WHERE session_id = $1")
            .bind(&original_session)
            .fetch_one(&pool)
            .await
            .expect("old session after recovery");
    assert_eq!(old_status, "disconnected");
    let lease_counts: (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE lease_id = $2)
         FROM dispatch_leases WHERE attempt_id = $1",
    )
    .bind(&attempt_id)
    .bind(&lease_id)
    .fetch_one(&pool)
    .await
    .expect("lease counts after reconnect");
    assert_eq!(lease_counts, (1, 1));
    recovered.close(None).await.expect("close recovered worker");
    wait_worker_connection(&pool, &environment_id, 0).await;

    let (mut left, mut right) = tokio::join!(
        connect_worker_with_id(&session, address, &environment_id, "worker01"),
        connect_worker_with_id(&session, address, &environment_id, "worker01"),
    );
    let (left_frame, right_frame) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(5), left.next()),
        tokio::time::timeout(Duration::from_secs(5), right.next()),
    );
    let mut assignments = 0;
    let mut conflicts = 0;
    for frame in [left_frame, right_frame] {
        let frame = frame
            .expect("concurrent registration timeout")
            .expect("concurrent registration closed")
            .expect("concurrent registration frame");
        let Message::Text(text) = frame else {
            panic!("unexpected concurrent registration frame");
        };
        if text == ErrorEnvelope::CONFLICT {
            conflicts += 1;
            continue;
        }
        let value = serde_json::from_str(&text).expect("concurrent assignment JSON");
        let Ok(WsMessage::Task {
            attempt_id: concurrent_attempt,
            lease_id: concurrent_lease,
            ..
        }) = orion_contracts::decode_ws_message(&value)
        else {
            panic!("concurrent registration did not return a task or conflict");
        };
        assert_eq!(
            (concurrent_attempt, concurrent_lease),
            (attempt_id.clone(), lease_id.clone())
        );
        assignments += 1;
    }
    assert_eq!((assignments, conflicts), (1, 1));
    wait_worker_connection(&pool, &environment_id, 1).await;
    let _ = left.close(None).await;
    let _ = right.close(None).await;
    wait_worker_connection(&pool, &environment_id, 0).await;
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("serve did not stop")
        .expect("serve task")
        .expect("serve result");
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd56_reconnect_after_timed_out_registration_commit() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = isolated_config(&session).await;
    config.insert("ORION_LISTEN".to_owned(), available_address().to_string());
    let loaded = orion_server::load_config(|name| config.get(name).cloned()).expect("config");
    let state = AppState::from_config(&loaded).await.expect("app state");
    state
        .migrate(Duration::from_secs(60))
        .await
        .expect("migrate");
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("fixture pool");
    let db = OrionDb::new(pool.clone(), SystemClock, RandomIdGenerator);
    let environment_id = unique_id("env-prd56-commit");
    let task = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.clone(),
            idempotency_key: unique_id("idem-prd56-commit"),
            targets: vec!["//app:commit".to_owned()],
            source: None,
            request_id: unique_id("req-prd56-commit"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("task");
    let address = available_address();
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .expect("listener");
    let shutdown = state.shutdown().clone();
    let server = tokio::spawn(orion_server::serve(listener, state.clone()));

    let mut gate = pool.acquire().await.expect("commit gate connection");
    sqlx::query("SELECT pg_advisory_lock(68422001)")
        .execute(&mut *gate)
        .await
        .expect("lock commit gate");
    sqlx::raw_sql(
        "CREATE SEQUENCE delayed_commit_attempts;
         CREATE FUNCTION delay_session_commit() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             PERFORM nextval('delayed_commit_attempts');
             PERFORM pg_advisory_xact_lock(68422001);
             RETURN NEW;
         END $$;
         CREATE CONSTRAINT TRIGGER delay_session_commit AFTER INSERT ON worker_sessions
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION delay_session_commit();",
    )
    .execute(&pool)
    .await
    .expect("install delayed commit fixture");
    let mut timed_out =
        connect_worker_with_id(&session, address, &environment_id, "worker01").await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let attempted: bool =
                sqlx::query_scalar("SELECT is_called FROM delayed_commit_attempts")
                    .fetch_one(&pool)
                    .await
                    .expect("commit gate marker");
            if attempted {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("registration did not reach commit");
    let response = tokio::time::timeout(Duration::from_secs(5), timed_out.next())
        .await
        .expect("registration timeout response deadline")
        .expect("timed-out registration closed")
        .expect("timed-out registration response");
    assert!(matches!(response, Message::Text(code) if code == ErrorEnvelope::UNAVAILABLE));
    drop(timed_out);

    // A retry while the original COMMIT is still blocked must not forget its ID.
    let mut before_commit =
        connect_worker_with_id(&session, address, &environment_id, "worker01").await;
    let response = tokio::time::timeout(Duration::from_secs(5), before_commit.next())
        .await
        .expect("retry while commit is blocked timed out")
        .expect("retry while commit is blocked closed")
        .expect("retry while commit is blocked response");
    assert!(matches!(response, Message::Text(code) if code == ErrorEnvelope::UNAVAILABLE));
    drop(before_commit);
    sqlx::query("SELECT pg_advisory_unlock(68422001)")
        .execute(&mut *gate)
        .await
        .expect("release commit gate");
    drop(gate);
    tokio::time::timeout(
        Duration::from_secs(5),
        sqlx::raw_sql(
            "DROP TRIGGER delay_session_commit ON worker_sessions;
         DROP FUNCTION delay_session_commit();
         DROP SEQUENCE delayed_commit_attempts;",
        )
        .execute(&pool),
    )
    .await
    .expect("delayed commit fixture cleanup timeout")
    .expect("remove delayed commit fixture");
    let old_status: Option<String> = sqlx::query_scalar(
        "SELECT status FROM worker_sessions WHERE environment_id = $1 AND worker_id = 'worker01'",
    )
    .bind(&environment_id)
    .fetch_optional(&pool)
    .await
    .expect("timed-out session status");
    assert_eq!(
        old_status.as_deref(),
        Some("connected"),
        "the delayed commit must become visible after the client timeout"
    );

    let mut recovered =
        connect_worker_with_id(&session, address, &environment_id, "worker01").await;
    let frame = tokio::time::timeout(Duration::from_secs(5), recovered.next())
        .await
        .expect("recovery after commit timeout")
        .expect("recovery connection closed")
        .expect("recovery frame");
    let Message::Text(text) = frame else {
        panic!("recovery did not return a task");
    };
    let value = serde_json::from_str(&text).expect("recovery assignment JSON");
    let Ok(WsMessage::Task {
        task_id,
        attempt_id,
        lease_id,
        ..
    }) = orion_contracts::decode_ws_message(&value)
    else {
        panic!("recovery did not return an assignment");
    };
    assert_eq!(
        (task_id, attempt_id.clone()),
        (task.task_id, task.attempt_id)
    );
    let counts: (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE lease_id = $2) FROM dispatch_leases WHERE attempt_id = $1",
    ).bind(&attempt_id).bind(&lease_id).fetch_one(&pool).await.expect("recovery lease counts");
    assert_eq!(counts, (1, 1));
    let statuses: (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE status = 'connected'), count(*) FILTER (WHERE status = 'disconnected')
         FROM worker_sessions WHERE environment_id = $1 AND worker_id = 'worker01'",
    ).bind(&environment_id).fetch_one(&pool).await.expect("recovery session counts");
    assert_eq!(statuses, (1, 1));
    recovered.close(None).await.expect("close recovered worker");
    wait_worker_connection(&pool, &environment_id, 0).await;
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("serve did not stop")
        .expect("serve task")
        .expect("serve result");
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd56_protocol_heartbeat_and_timeout() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = isolated_config(&session).await;
    config.insert("ORION_LISTEN".to_owned(), available_address().to_string());
    let loaded = orion_server::load_config(|name| config.get(name).cloned()).expect("config");
    let state = AppState::from_config(&loaded).await.expect("app state");
    state
        .migrate(Duration::from_secs(60))
        .await
        .expect("migrate");
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("fixture pool");
    let db = OrionDb::new(pool.clone(), SystemClock, RandomIdGenerator);
    let environment_id = unique_id("env-prd56");
    let task = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.clone(),
            idempotency_key: unique_id("idem-prd56"),
            targets: vec!["//app:prd56".to_owned()],
            source: None,
            request_id: unique_id("req-prd56"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("task");
    sqlx::query(
        "INSERT INTO build_log_cursors
         (attempt_id, environment_id, status, updated_at)
         VALUES ($1, $2, 'pending', now())",
    )
    .bind(&task.attempt_id)
    .bind(&environment_id)
    .execute(&pool)
    .await
    .expect("log cursor");
    let address = available_address();
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .expect("listener");
    let shutdown = state.shutdown().clone();
    let server = tokio::spawn(orion_server::serve(listener, state.clone()));
    let (mut worker, task_id, _, _) = open_worker(&session, address, &environment_id).await;
    assert_eq!(task_id, task.task_id);
    let last_seen: String = sqlx::query_scalar(
        "SELECT last_seen_at::text FROM worker_sessions
         WHERE environment_id = $1 AND worker_id = 'worker01'",
    )
    .bind(&environment_id)
    .fetch_one(&pool)
    .await
    .expect("initial session timestamp");
    let lease: (String, String) = sqlx::query_as(
        "SELECT status, expires_at::text FROM dispatch_leases
         WHERE environment_id = $1 AND attempt_id = $2",
    )
    .bind(&environment_id)
    .bind(&task.attempt_id)
    .fetch_one(&pool)
    .await
    .expect("initial lease");
    for _ in 0..2 {
        let frame = tokio::time::timeout(Duration::from_secs(7), worker.next())
            .await
            .expect("protocol Ping timeout")
            .expect("protocol Ping connection closed")
            .expect("protocol Ping frame");
        let Message::Ping(payload) = frame else {
            panic!("expected protocol Ping");
        };
        assert!(payload.is_empty());
        worker
            .send(Message::Pong(payload))
            .await
            .expect("protocol Pong");
    }
    tokio::time::sleep(Duration::from_secs(11)).await;
    wait_worker_connection(&pool, &environment_id, 1).await;
    let after_pong: String = sqlx::query_scalar(
        "SELECT last_seen_at::text FROM worker_sessions
         WHERE environment_id = $1 AND worker_id = 'worker01'",
    )
    .bind(&environment_id)
    .fetch_one(&pool)
    .await
    .expect("session timestamp after Pong");
    assert_eq!(after_pong, last_seen);
    worker.close(None).await.expect("close worker");
    wait_worker_connection(&pool, &environment_id, 0).await;
    let after_close: (String, String) = sqlx::query_as(
        "SELECT status, expires_at::text FROM dispatch_leases
         WHERE environment_id = $1 AND attempt_id = $2",
    )
    .bind(&environment_id)
    .bind(&task.attempt_id)
    .fetch_one(&pool)
    .await
    .expect("lease after disconnect");
    assert_eq!(after_close, lease);

    let timeout_environment = unique_id("env-prd56-timeout");
    let timeout_task = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: timeout_environment.clone(),
            idempotency_key: unique_id("idem-prd56"),
            targets: vec!["//app:prd56-timeout".to_owned()],
            source: None,
            request_id: unique_id("req-prd56"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("timeout task");
    sqlx::query(
        "INSERT INTO build_log_cursors
         (attempt_id, environment_id, status, updated_at)
         VALUES ($1, $2, 'pending', now())",
    )
    .bind(&timeout_task.attempt_id)
    .bind(&timeout_environment)
    .execute(&pool)
    .await
    .expect("timeout log cursor");
    let (proxy, resume, paused, proxy_task) = start_gated_proxy(address).await;
    let worker = connect_worker_with_id(&session, proxy, &timeout_environment, "worker01").await;
    assert!(paused.load(std::sync::atomic::Ordering::SeqCst));
    wait_worker_connection(&pool, &timeout_environment, 1).await;
    let timeout_lease = wait_lease(&pool, &timeout_environment, &timeout_task.attempt_id).await;
    wait_worker_connection(&pool, &timeout_environment, 0).await;
    let after_timeout = wait_lease(&pool, &timeout_environment, &timeout_task.attempt_id).await;
    assert_eq!(after_timeout, timeout_lease);
    drop(worker);
    let _ = resume.send_replace(true);
    proxy_task.abort();
    let _ = proxy_task.await;
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("serve did not stop")
        .expect("serve task")
        .expect("serve result");
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd57_temporary_pool_and_s3_failures_recover() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = isolated_config(&session).await;
    config.insert("ORION_LISTEN".to_owned(), available_address().to_string());
    seed_readiness(&config).await;
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("fixture pool");
    let direct_database_url = config["ORION_DATABASE_URL"].clone();

    let database_proxy = start_fault_proxy(&session).await;
    let database_url = direct_database_url.replacen(
        &format!(":{}", session.postgres_port()),
        &format!(":{}", database_proxy.address.port()),
        1,
    );
    config.insert("ORION_DATABASE_URL".to_owned(), database_url);
    let loaded = orion_server::load_config(|name| config.get(name).cloned()).expect("config");
    let state = AppState::from_config(&loaded).await.expect("app state");
    state
        .migrate(Duration::from_secs(60))
        .await
        .expect("migrate");
    state.mark_startup_ready();
    let address = available_address();
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .expect("listener");
    let shutdown = state.shutdown().clone();
    let server = tokio::spawn(orion_server::serve(listener, state));
    assert_eq!(
        readiness(address).await,
        (200, orion_contracts::ReadyResponse::ready())
    );
    let _ = database_proxy.stall.send_replace(true);
    assert_eq!(
        readiness(address).await,
        (503, orion_contracts::ReadyResponse::unavailable())
    );
    assert!(!server.is_finished());
    assert!(
        async_health(address)
            .await
            .expect("liveness during pool failure")
            .starts_with("HTTP/1.1 200")
    );
    let _ = database_proxy.stall.send_replace(false);
    assert_eq!(
        readiness(address).await,
        (200, orion_contracts::ReadyResponse::ready())
    );
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("database recovery serve did not stop")
        .expect("database recovery serve task")
        .expect("database recovery serve result");
    database_proxy.stop().await;

    config.insert("ORION_DATABASE_URL".to_owned(), direct_database_url);
    let storage_proxy = start_s3_fault_proxy(&session).await;
    config.insert(
        "ORION_S3_ENDPOINT".to_owned(),
        format!("http://{}", storage_proxy.address),
    );
    let loaded = orion_server::load_config(|name| config.get(name).cloned()).expect("config");
    let state = AppState::from_config(&loaded).await.expect("app state");
    state.mark_startup_ready();
    let address = available_address();
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .expect("listener");
    let shutdown = state.shutdown().clone();
    let server = tokio::spawn(orion_server::serve(listener, state));
    let _ = storage_proxy.stall.send_replace(true);
    assert_eq!(
        readiness(address).await,
        (503, orion_contracts::ReadyResponse::unavailable())
    );
    assert!(!server.is_finished());
    assert!(
        async_health(address)
            .await
            .expect("liveness during S3 failure")
            .starts_with("HTTP/1.1 200")
    );
    let _ = storage_proxy.stall.send_replace(false);
    assert_eq!(
        readiness(address).await,
        (200, orion_contracts::ReadyResponse::ready())
    );
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("storage recovery serve did not stop")
        .expect("storage recovery serve task")
        .expect("storage recovery serve result");
    storage_proxy.stop().await;
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd57_lock_loss_closes_listener_and_exits_nonzero() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let config = lock_config(isolated_config(&session).await, &session, "runtime-loss");
    let (mut process, address) = spawn_at(&config).await;
    wait_healthy(&mut process.0, address);
    let pid = lock_pid(&config).await;
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("termination pool");
    let terminated = sqlx::query_scalar::<_, bool>("SELECT pg_terminate_backend($1)")
        .bind(pid)
        .fetch_one(&pool)
        .await
        .expect("terminate lock connection");
    assert!(terminated);
    let output = wait_output_async(process).await;
    assert!(!output.status.success());
    assert!(TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_err());
    wait_lock_count(&config, 0).await;
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd57_unrecoverable_pool_configuration_never_binds() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = isolated_config(&session).await;
    let address = available_address();
    config.insert("ORION_LISTEN".to_owned(), address.to_string());
    config.insert("ORION_DB_MAX_CONNECTIONS".to_owned(), "0".to_owned());
    let process = spawn_server(&config);
    let output = wait_output(process);
    assert!(!output.status.success());
    assert!(TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_err());
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd10_structured_logs_are_bounded_and_redacted() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = isolated_config(&session).await;
    let address = available_address();
    config.insert("ORION_LISTEN".to_owned(), address.to_string());
    seed_readiness(&config).await;
    let mut process = spawn_server_with_diagnostics(&config);
    wait_healthy(&mut process.0, address);
    let mut stream = tokio::net::TcpStream::connect(address)
        .await
        .expect("log request connection");
    stream
        .write_all(
            b"GET /v1/ready HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nx-request-id: req-prd10-log\r\nauthorization: Bearer prd10-authorization-canary\r\n\r\n",
        )
        .await
        .expect("log request write");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .await
        .expect("log request response");
    assert!(response.starts_with("HTTP/1.1 200"));
    send_signal(&process, "-TERM");
    let output = wait_output_async(process).await;
    assert!(output.status.success());
    let logs = String::from_utf8(output.stderr).expect("structured logs UTF-8");
    let mut matched = false;
    for line in logs.lines() {
        let event: serde_json::Value = serde_json::from_str(line).expect("structured JSON log");
        if event["request_id"] == "req-prd10-log" {
            assert_eq!(event["route"], "/v1/ready");
            assert_eq!(event["status"], 200);
            assert!(event["duration_ms"].as_u64().is_some());
            assert_eq!(event["dependency_kind"], "readiness");
            assert!(event.get("payload").is_none());
            matched = true;
        }
    }
    assert!(matched, "request log was not emitted");
    for canary in [
        "prd10-authorization-canary",
        "192.168.1.30",
        config["ORION_DATABASE_URL"].as_str(),
        config["ORION_JWT_HMAC_SECRET"].as_str(),
        config["ORION_S3_SECRET_ACCESS_KEY"].as_str(),
        session.rustfs_endpoint().expect("RustFS endpoint").as_str(),
    ] {
        assert!(!logs.contains(canary), "log contains a forbidden value");
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd21_cancel_before_waiter_is_not_lost() {
    let shutdown = orion_server::Shutdown::new(Duration::from_secs(1));
    shutdown.cancel();
    tokio::time::timeout(Duration::from_millis(100), shutdown.cancelled())
        .await
        .expect("cancellation before waiting must be observed");
    shutdown.cancel();
    tokio::time::timeout(Duration::from_millis(100), shutdown.cancelled())
        .await
        .expect("repeated cancellation must remain idempotent");
}

struct FaultProxy {
    address: SocketAddr,
    stall: tokio::sync::watch::Sender<bool>,
    close: tokio::sync::watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

async fn wait_fault_release(
    stall: &mut tokio::sync::watch::Receiver<bool>,
    close: &mut tokio::sync::watch::Receiver<bool>,
) -> bool {
    loop {
        if !*stall.borrow_and_update() {
            return true;
        }
        tokio::select! {
            _ = stall.changed() => {}
            _ = close.changed() => return false,
        }
    }
}

async fn forward_with_fault_gate(
    client: tokio::net::TcpStream,
    upstream: tokio::net::TcpStream,
    mut stall: tokio::sync::watch::Receiver<bool>,
    mut close: tokio::sync::watch::Receiver<bool>,
) {
    let (mut client_read, mut client_write) = client.into_split();
    let (mut upstream_read, mut upstream_write) = upstream.into_split();
    loop {
        if !wait_fault_release(&mut stall, &mut close).await {
            return;
        }
        tokio::select! {
            _ = stall.changed() => {}
            _ = close.changed() => return,
            _ = tokio::io::copy(&mut client_read, &mut upstream_write) => return,
            _ = tokio::io::copy(&mut upstream_read, &mut client_write) => return,
        }
    }
}

async fn start_fault_proxy_on_port(port: u16) -> FaultProxy {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("fault proxy listener");
    let address = listener.local_addr().expect("fault proxy address");
    let upstream: SocketAddr = format!("127.0.0.1:{port}")
        .parse()
        .expect("upstream address");
    let (stall, _) = tokio::sync::watch::channel(false);
    let (close, mut close_rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn({
        let stall = stall.clone();
        async move {
            let mut connections = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    _ = close_rx.changed() => {
                        connections.abort_all();
                        break;
                    }
                    accepted = listener.accept() => {
                        let Ok((client, _)) = accepted else {
                            continue;
                        };
                        let Ok(upstream) = tokio::net::TcpStream::connect(upstream).await else {
                            continue;
                        };
                        connections.spawn(forward_with_fault_gate(
                            client,
                            upstream,
                            stall.subscribe(),
                            close_rx.clone(),
                        ));
                    }
                }
            }
            while connections.join_next().await.is_some() {}
        }
    });
    FaultProxy {
        address,
        stall,
        close,
        task,
    }
}

async fn start_fault_proxy(session: &InfraSession) -> FaultProxy {
    start_fault_proxy_on_port(
        session
            .postgres_port()
            .parse::<u16>()
            .expect("postgres port"),
    )
    .await
}

async fn start_s3_fault_proxy(session: &InfraSession) -> FaultProxy {
    let port = session
        .rustfs_endpoint()
        .expect("RustFS endpoint")
        .strip_prefix("http://127.0.0.1:")
        .expect("loopback RustFS endpoint")
        .parse::<u16>()
        .expect("RustFS port");
    start_fault_proxy_on_port(port).await
}

impl FaultProxy {
    async fn stop(self) {
        let _ = self.close.send(true);
        let _ = self.task.await;
    }
}

fn test_advisory_lock_key(config: &HashMap<String, String>) -> i64 {
    let mut config = config.clone();
    config.insert("ORION_LISTEN".to_owned(), "127.0.0.1:9".to_owned());
    orion_server::load_config(|name| config.get(name).cloned())
        .expect("lock config")
        .advisory_lock_key()
}

async fn lock_pid(config: &HashMap<String, String>) -> i32 {
    let key = test_advisory_lock_key(config);
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("lock inspection pool");
    for _ in 0..100 {
        let pid = sqlx::query_scalar::<_, Option<i32>>(
            "SELECT pid FROM pg_locks
             WHERE locktype = 'advisory'
               AND ((classid::bigint << 32) | objid::bigint) = $1",
        )
        .bind(key)
        .fetch_optional(&pool)
        .await
        .expect("advisory lock PID")
        .flatten();
        if let Some(pid) = pid {
            pool.close().await;
            return pid;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("advisory lock was not acquired");
}

async fn wait_lock_count(config: &HashMap<String, String>, expected: i64) {
    let key = test_advisory_lock_key(config);
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("lock count pool");
    for _ in 0..100 {
        let count = sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM pg_locks
             WHERE locktype = 'advisory'
               AND ((classid::bigint << 32) | objid::bigint) = $1",
        )
        .bind(key)
        .fetch_one(&pool)
        .await
        .expect("lock count");
        if count == expected {
            pool.close().await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("advisory lock count did not reach {expected}");
}

async fn session_status(config: &HashMap<String, String>, session_id: &str) -> String {
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("session status pool");
    let status = sqlx::query_scalar("SELECT status FROM worker_sessions WHERE session_id = $1")
        .bind(session_id)
        .fetch_one(&pool)
        .await
        .expect("session status");
    pool.close().await;
    status
}

fn lock_config(
    mut config: HashMap<String, String>,
    session: &InfraSession,
    test_name: &str,
) -> HashMap<String, String> {
    config.insert(
        "ORION_LOCK_KEY".to_owned(),
        format!("orion2-test-{}-{test_name}", session.run_id()),
    );
    config
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd03_lock_conflict_neither_fences_nor_binds() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let config = lock_config(isolated_config(&session).await, &session, "conflict");
    let (mut first, first_address) = spawn_at(&config).await;
    wait_healthy(&mut first.0, first_address);
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("session fixture pool");
    let db = OrionDb::new(pool.clone(), SystemClock, RandomIdGenerator);
    let session_id = db
        .register_session(RegisterSession {
            environment_id: unique_id("env-prd03-conflict"),
            worker_id: "worker01".to_owned(),
            hostname: "worker-host01".to_owned(),
            credential_id: unique_id("cred-prd03-conflict"),
            request_id: unique_id("req-prd03-conflict"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("connected session");

    let (second, second_address) = spawn_at(&config).await;
    let output = wait_output(second);
    assert!(!output.status.success());
    assert!(TcpStream::connect_timeout(&second_address, Duration::from_millis(100)).is_err());
    assert!(
        health(first_address)
            .expect("first health")
            .starts_with("HTTP/1.1 200")
    );
    assert_eq!(session_status(&config, &session_id).await, "connected");
    drop(first);
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd03_lock_loss_closes_listener_and_exits_nonzero() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let config = lock_config(isolated_config(&session).await, &session, "loss");
    let (mut process, address) = spawn_at(&config).await;
    wait_healthy(&mut process.0, address);
    let pid = lock_pid(&config).await;
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("termination pool");
    let terminated = sqlx::query_scalar::<_, bool>("SELECT pg_terminate_backend($1)")
        .bind(pid)
        .fetch_one(&pool)
        .await
        .expect("terminate lock connection");
    assert!(terminated);

    let output = wait_output(process);
    assert!(!output.status.success());
    assert!(TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_err());
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd03_restart_reacquires_lock_before_session_fence() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let config = lock_config(isolated_config(&session).await, &session, "restart");
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("restart fixture pool");
    orion_db::migrate(&pool).await.expect("fixture migration");
    let db = OrionDb::new(pool.clone(), SystemClock, RandomIdGenerator);
    let environment_id = unique_id("env-prd03-restart");
    let session_id = db
        .register_session(RegisterSession {
            environment_id: environment_id.clone(),
            worker_id: "worker01".to_owned(),
            hostname: "worker-host01".to_owned(),
            credential_id: unique_id("cred-prd03-restart"),
            request_id: unique_id("req-prd03-restart"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("connected session");

    let (mut first, first_address) = spawn_at(&config).await;
    wait_healthy(&mut first.0, first_address);
    assert_eq!(session_status(&config, &session_id).await, "disconnected");
    first.0.kill().expect("stop first process");
    first.0.wait().expect("reap first process");
    wait_lock_count(&config, 0).await;
    let restarted_session_id = db
        .register_session(RegisterSession {
            environment_id,
            worker_id: "worker02".to_owned(),
            hostname: "worker-host02".to_owned(),
            credential_id: unique_id("cred-prd03-restarted"),
            request_id: unique_id("req-prd03-restarted"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("new connected session before restart");
    assert_eq!(
        session_status(&config, &restarted_session_id).await,
        "connected"
    );

    let (mut second, second_address) = spawn_at(&config).await;
    wait_healthy(&mut second.0, second_address);
    assert_eq!(
        session_status(&config, &restarted_session_id).await,
        "disconnected"
    );
    wait_lock_count(&config, 1).await;
    drop(second);
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd03_lock_loss_during_migration_never_binds() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let config = lock_config(isolated_config(&session).await, &session, "startup-loss");
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("startup fault pool");
    orion_db::migrate(&pool).await.expect("fixture migration");
    let mut migration_block = pool.begin().await.expect("migration lock transaction");
    sqlx::query("LOCK TABLE _sqlx_migrations IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *migration_block)
        .await
        .expect("block startup migration");

    let (process, address) = spawn_at(&config).await;
    let pid = lock_pid(&config).await;
    let terminated = sqlx::query_scalar::<_, bool>("SELECT pg_terminate_backend($1)")
        .bind(pid)
        .fetch_one(&pool)
        .await
        .expect("terminate startup lock connection");
    assert!(terminated);
    let output = wait_output(process);
    assert!(!output.status.success());
    assert!(TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_err());
    drop(migration_block);
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd03_stalled_lock_probe_times_out_and_exits_nonzero() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let proxy = start_fault_proxy(&session).await;
    let mut config = lock_config(isolated_config(&session).await, &session, "proxy-stall");
    config.insert("ORION_SHUTDOWN_TIMEOUT_SECONDS".to_owned(), "1".to_owned());
    config.insert(
        "ORION_DATABASE_URL".to_owned(),
        postgres_connect_url(
            "127.0.0.1",
            &proxy.address.port().to_string(),
            session.postgres_database(),
            session.postgres_user(),
            &session.postgres_password().expect("postgres password"),
        )
        .expect("proxy database URL")
        .as_url(),
    );
    seed_readiness(&config).await;
    let address = available_address();
    config.insert("ORION_LISTEN".to_owned(), address.to_string());
    let mut process = spawn_server_with_diagnostics(&config);
    wait_healthy_async(&mut process.0, address).await;
    let _ = proxy.stall.send_replace(true);

    let output = wait_output_async(process).await;
    assert!(!output.status.success());
    let diagnostics = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(diagnostics.contains("advisory lock lost"), "{diagnostics}");
    assert!(TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_err());
    proxy.stop().await;
}

fn postgres_exec(session: &InfraSession, sql: &str) {
    let container = format!("orion2-{}-postgres-1", session.run_id());
    let mut child = Command::new("docker")
        .args(["exec", "-i", &container, "psql", "--no-psqlrc"])
        .args([
            "--set",
            "ON_ERROR_STOP=1",
            "--username",
            session.postgres_user(),
            "--dbname",
            session.postgres_database(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("postgres rotation command");
    child
        .stdin
        .take()
        .expect("postgres rotation stdin")
        .write_all(sql.as_bytes())
        .expect("postgres rotation input");
    assert!(
        child.wait().expect("postgres rotation status").success(),
        "postgres rotation command failed"
    );
}

fn storage_container(session: &InfraSession) -> String {
    format!("orion2-{}-rustfs-init-1", session.run_id())
}

fn storage_exec(session: &InfraSession, environment: &[(&str, &str)], script: &str) -> Output {
    let mut command = Command::new("docker");
    command.arg("exec");
    for (name, value) in environment {
        command.arg("-e").arg(format!("{name}={value}"));
    }
    command
        .arg(storage_container(session))
        .args(["/bin/sh", "-c", script]);
    command.output().expect("storage container command")
}

fn write_storage_secret(container: &str, path: &str, value: &str) {
    let mut child = Command::new("docker")
        .args(["exec", "-i", container, "/bin/sh", "-c"])
        .arg(format!("umask 077; cat > {path}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("write test secret");
    child
        .stdin
        .take()
        .expect("secret stdin")
        .write_all(value.as_bytes())
        .expect("secret bytes");
    assert!(child.wait().expect("secret write status").success());
}

fn bootstrap_attempt(session: &InfraSession, server_id: &str, server_secret: &str) -> Output {
    let container = storage_container(session);
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/deploy/bootstrap-storage.sh");
    let copied = Command::new("docker")
        .arg("cp")
        .arg(script)
        .arg(format!("{container}:/tmp/bootstrap-storage.sh"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("copy bootstrap script");
    assert!(copied.success());
    for (path, value) in [
        (
            "/tmp/orion2-admin-id",
            session.s3_access_key_id().expect("admin id"),
        ),
        (
            "/tmp/orion2-admin-secret",
            session.s3_secret_access_key().expect("admin secret"),
        ),
        ("/tmp/orion2-server-id", server_id.to_owned()),
        ("/tmp/orion2-server-secret", server_secret.to_owned()),
    ] {
        write_storage_secret(&container, path, &value);
    }
    let policy_name = format!("orion2-{}-server", session.run_id());
    let output = storage_exec(
        session,
        &[("POLICY_NAME", &policy_name)],
        "export ORION_STORAGE_ADMIN_ACCESS_KEY_FILE=/tmp/orion2-admin-id
         export ORION_STORAGE_ADMIN_SECRET_KEY_FILE=/tmp/orion2-admin-secret
         export ORION_STORAGE_SERVER_ACCESS_KEY_FILE=/tmp/orion2-server-id
         export ORION_STORAGE_SERVER_SECRET_KEY_FILE=/tmp/orion2-server-secret
         export ORION_STORAGE_BUCKET=\"${ORION_TEST_S3_BUCKET}\"
         export ORION_STORAGE_POLICY_NAME=\"${POLICY_NAME}\"
         /tmp/bootstrap-storage.sh",
    );
    let cleanup = storage_exec(
        session,
        &[],
        "rm -f /tmp/orion2-admin-id /tmp/orion2-admin-secret /tmp/orion2-server-id /tmp/orion2-server-secret",
    );
    assert!(cleanup.status.success());
    output
}

fn bootstrap_storage(session: &InfraSession, server_id: &str, server_secret: &str) {
    let output = bootstrap_attempt(session, server_id, server_secret);
    assert!(output.status.success(), "storage bootstrap failed");
}

fn normalize_policy(mut policy: serde_json::Value) -> serde_json::Value {
    for statement in policy["Statement"]
        .as_array_mut()
        .expect("policy statements")
    {
        for key in ["Action", "Resource"] {
            if statement[key].is_string() {
                statement[key] = serde_json::Value::Array(vec![statement[key].take()]);
            }
            if let Some(values) = statement[key].as_array_mut() {
                values.sort_by_key(|value| value.to_string());
            }
        }
        if let Some(prefixes) = statement
            .pointer_mut("/Condition/StringLike/s3:prefix")
            .and_then(serde_json::Value::as_array_mut)
        {
            prefixes.sort_by_key(|value| value.to_string());
        }
    }
    policy
}

fn storage_policy(session: &InfraSession) -> serde_json::Value {
    let policy_name = format!("orion2-{}-server", session.run_id());
    let output = storage_exec(
        session,
        &[("POLICY_NAME", &policy_name)],
        "home=$(mktemp -d)
         trap 'rm -rf -- \"${home}\"' EXIT
         export HOME=\"${home}\"
         /usr/bin/rc --quiet alias set inspect http://rustfs:9000 \"${ORION_TEST_S3_ACCESS_KEY_ID}\" \"${ORION_TEST_S3_SECRET_ACCESS_KEY}\"
         /usr/bin/rc --json admin policy info inspect \"${POLICY_NAME}\"",
    );
    assert!(output.status.success());
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).expect("policy JSON");
    value["policy"]["policy"].clone()
}

fn storage_lifecycle(session: &InfraSession) -> serde_json::Value {
    let output = storage_exec(
        session,
        &[],
        r#"home=$(mktemp -d)
trap 'rm -rf -- "${home}"' EXIT
export HOME="${home}"
/usr/bin/rc --quiet alias set inspect http://rustfs:9000 "${ORION_TEST_S3_ACCESS_KEY_ID}" "${ORION_TEST_S3_SECRET_ACCESS_KEY}"
/usr/bin/rc --json bucket lifecycle rule export "inspect/${ORION_TEST_S3_BUCKET}""#,
    );
    assert!(output.status.success());
    serde_json::from_slice(&output.stdout).expect("lifecycle JSON")
}

fn restrict_storage_to_sentinel(session: &InfraSession) {
    let policy_name = format!("orion2-{}-server", session.run_id());
    let output = storage_exec(
        session,
        &[("POLICY_NAME", &policy_name)],
        r#"home=$(mktemp -d)
trap 'rm -rf -- "${home}"' EXIT
export HOME="${home}"
/usr/bin/rc --quiet alias set admin http://rustfs:9000 "${ORION_TEST_S3_ACCESS_KEY_ID}" "${ORION_TEST_S3_SECRET_ACCESS_KEY}"
jq -n --arg bucket "${ORION_TEST_S3_BUCKET}" '{
  Version: "2012-10-17",
  Statement: [{
    Effect: "Allow",
    Action: ["s3:GetObject"],
    Resource: ("arn:aws:s3:::" + $bucket + "/.readiness/sentinel")
  }]
}' > /tmp/orion2-sentinel-policy.json
/usr/bin/rc admin policy create admin "${POLICY_NAME}" /tmp/orion2-sentinel-policy.json"#,
    );
    assert!(output.status.success());
}

async fn anonymous_status(endpoint: &str, method: &str, target: &str) -> u16 {
    let host = endpoint
        .strip_prefix("http://")
        .expect("loopback HTTP endpoint");
    let mut stream = tokio::net::TcpStream::connect(host)
        .await
        .expect("anonymous connection");
    let body = if method == "PUT" { "denied" } else { "" };
    let request = format!(
        "{method} {target} HTTP/1.1\r\nHost: {host}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.expect("request");
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut response))
        .await
        .expect("anonymous response timeout")
        .expect("anonymous response");
    String::from_utf8_lossy(&response)
        .split_whitespace()
        .nth(1)
        .expect("HTTP status")
        .parse()
        .expect("numeric HTTP status")
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd04_private_bootstrap_enforces_least_privilege() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = lock_config(isolated_config(&session).await, &session, "policy");
    let admin_id = session.s3_access_key_id().expect("admin id");
    let admin_secret = session.s3_secret_access_key().expect("admin secret");
    let rejected = bootstrap_attempt(&session, &admin_id, &admin_secret);
    assert!(!rejected.status.success());
    let diagnostics = format!(
        "{}{}",
        String::from_utf8_lossy(&rejected.stdout),
        String::from_utf8_lossy(&rejected.stderr)
    );
    assert!(!diagnostics.contains(&admin_secret));

    let server_id = format!("orion2-{}-server", session.run_id());
    let server_secret = format!("server-secret-{}", session.run_id());
    bootstrap_storage(&session, &server_id, &server_secret);
    bootstrap_storage(&session, &server_id, &server_secret);
    let bucket = config["ORION_S3_BUCKET"].clone();
    let expected_policy = serde_json::json!({
        "Version": "2012-10-17",
        "Statement": [
            {
                "Sid": "Orion2ObjectAccess",
                "Effect": "Allow",
                "Action": ["s3:GetObject", "s3:PutObject", "s3:DeleteObject"],
                "Resource": [
                    format!("arn:aws:s3:::{bucket}/environment/*"),
                    format!("arn:aws:s3:::{bucket}/.preflight/*"),
                    format!("arn:aws:s3:::{bucket}/.readiness/sentinel")
                ]
            },
            {
                "Sid": "Orion2ScopedList",
                "Effect": "Allow",
                "Action": ["s3:ListBucket"],
                "Resource": format!("arn:aws:s3:::{bucket}"),
                "Condition": {
                    "StringLike": {
                        "s3:prefix": [".preflight/*", "environment/*", ".readiness/sentinel"]
                    }
                }
            }
        ]
    });
    assert_eq!(
        normalize_policy(storage_policy(&session)),
        normalize_policy(expected_policy)
    );

    config.insert("ORION_S3_ACCESS_KEY_ID".to_owned(), server_id.clone());
    config.insert(
        "ORION_S3_SECRET_ACCESS_KEY".to_owned(),
        server_secret.clone(),
    );
    let store = config_store(&config);
    orion_logs::ObjectStore::head_object(&store, orion_logs::READINESS_SENTINEL_KEY)
        .await
        .expect("server reads sentinel");
    for key in [
        format!(".preflight/{}", unique_id("boot-prd04")),
        format!(
            "environment/{}/{}/log/1.json",
            unique_id("env-prd04"),
            unique_id("attempt-prd04")
        ),
    ] {
        orion_logs::ObjectStore::put_if_absent(&store, &key, b"allowed")
            .await
            .expect("allowed prefix");
        orion_logs::ObjectStore::delete(&store, &key)
            .await
            .expect("delete allowed prefix");
    }
    for result in [
        orion_logs::ObjectStore::head_object(&store, "forbidden").await,
        orion_logs::ObjectStore::put_if_absent(&store, "forbidden", b"denied")
            .await
            .map(|_| ()),
    ] {
        let err = result.expect_err("forbidden object access");
        assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
        assert_eq!(err.error.message, "http 403");
    }
    let admin_denied = storage_exec(
        &session,
        &[
            ("SERVER_ID", &server_id),
            ("SERVER_SECRET", &server_secret),
        ],
        "home=$(mktemp -d)
         trap 'rm -rf -- \"${home}\"' EXIT
         export HOME=\"${home}\"
         /usr/bin/rc --quiet alias set server http://rustfs:9000 \"${SERVER_ID}\" \"${SERVER_SECRET}\"
         if /usr/bin/rc admin user ls server >/dev/null 2>&1; then
           exit 1
         fi",
    );
    assert!(admin_denied.status.success());

    for (method, target) in [
        ("PUT", format!("/{bucket}/.readiness/anonymous")),
        ("GET", format!("/{bucket}?list-type=2")),
        ("GET", format!("/{bucket}/.readiness/sentinel")),
    ] {
        let status = anonymous_status(&config["ORION_S3_ENDPOINT"], method, &target).await;
        assert!(
            matches!(status, 401 | 403),
            "anonymous {method} returned {status}"
        );
    }
    let (mut process, address) = spawn_at(&config).await;
    wait_healthy(&mut process.0, address);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd04_missing_readiness_sentinel_never_binds() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = lock_config(
        isolated_config(&session).await,
        &session,
        "missing-sentinel",
    );
    orion_logs::ObjectStore::delete(&config_store(&config), orion_logs::READINESS_SENTINEL_KEY)
        .await
        .expect("remove readiness sentinel");
    let address = available_address();
    config.insert("ORION_LISTEN".to_owned(), address.to_string());
    let process = spawn_server(&config);
    let output = wait_output(process);
    assert!(!output.status.success());
    assert!(TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_err());
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd47_roundtrip_cleans_boot_and_fails_closed() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = lock_config(isolated_config(&session).await, &session, "roundtrip");
    let server_id = format!("orion2-{}-server", session.run_id());
    let server_secret = format!("server-secret-{}", session.run_id());
    bootstrap_storage(&session, &server_id, &server_secret);
    config.insert("ORION_S3_ACCESS_KEY_ID".to_owned(), server_id.clone());
    config.insert(
        "ORION_S3_SECRET_ACCESS_KEY".to_owned(),
        server_secret.clone(),
    );
    assert_eq!(
        storage_lifecycle(&session),
        serde_json::json!({
            "rules": [{
                "id": "orion2-preflight-expiry",
                "status": "Enabled",
                "prefix": ".preflight/",
                "expiration": {"days": 1}
            }]
        })
    );

    let (mut process, address) = spawn_at(&config).await;
    wait_healthy(&mut process.0, address);
    drop(process);
    wait_lock_count(&config, 0).await;
    let listing = storage_exec(
        &session,
        &[],
        r#"home=$(mktemp -d)
trap 'rm -rf -- "${home}"' EXIT
export HOME="${home}"
/usr/bin/rc --quiet alias set inspect http://rustfs:9000 "${ORION_TEST_S3_ACCESS_KEY_ID}" "${ORION_TEST_S3_SECRET_ACCESS_KEY}"
/usr/bin/rc ls --recursive "inspect/${ORION_TEST_S3_BUCKET}/.preflight/""#,
    );
    assert!(listing.status.success());
    assert!(String::from_utf8_lossy(&listing.stdout).trim().is_empty());

    restrict_storage_to_sentinel(&session);
    let probe_key = ".preflight/policy-probe";
    let mut denied = false;
    for _ in 0..100 {
        match orion_logs::ObjectStore::put_if_absent(&config_store(&config), probe_key, b"probe")
            .await
        {
            Ok(_) => {
                orion_logs::ObjectStore::delete(
                    &config_store(&process_config(&session)),
                    probe_key,
                )
                .await
                .expect("remove early policy probe");
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(err) if err.error.message == "http 403" => {
                denied = true;
                break;
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(25)).await,
        }
    }
    assert!(denied, "restricted policy did not take effect");
    orion_logs::ObjectStore::head_object(
        &config_store(&config),
        orion_logs::READINESS_SENTINEL_KEY,
    )
    .await
    .expect("sentinel remains readable");
    let address = available_address();
    config.insert("ORION_LISTEN".to_owned(), address.to_string());
    let process = spawn_server_with_diagnostics(&config);
    let output = wait_output_async(process).await;
    assert!(!output.status.success());
    let diagnostics = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(diagnostics.contains("http 403"), "{diagnostics}");
    assert!(TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_err());
    assert_eq!(schema_version(&config).await, CURRENT_SCHEMA_VERSION);
    bootstrap_storage(&session, &server_id, &server_secret);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd45_sigterm_during_migration_cancels_without_binding_or_secrets() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = lock_config(
        isolated_config(&session).await,
        &session,
        "signal-migration",
    );
    config.insert("ORION_LISTEN".to_owned(), "127.0.0.1:9".to_owned());
    let loaded = orion_server::load_config(|name| config.get(name).cloned()).expect("config");
    assert_eq!(loaded.migration_timeout(), Duration::from_secs(60));
    assert_eq!(
        orion_server::ServerConfig::STARTUP_TIMEOUT_DEFAULT,
        Duration::from_secs(90)
    );
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("migration fixture pool");
    orion_db::migrate(&pool).await.expect("fixture migration");
    let mut migration_block = pool.begin().await.expect("migration block");
    sqlx::query("LOCK TABLE _sqlx_migrations IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *migration_block)
        .await
        .expect("block migration");
    let address = available_address();
    config.insert("ORION_LISTEN".to_owned(), address.to_string());
    config.insert("ORION_SHUTDOWN_TIMEOUT_SECONDS".to_owned(), "1".to_owned());
    let process = spawn_server_with_diagnostics(&config);
    let _pid = lock_pid(&config).await;
    assert!(
        wait_for_migration_lock(&config).await,
        "child did not reach migration lock wait"
    );
    send_signal(&process, "-TERM");
    let output = wait_output(process);
    assert!(!output.status.success());
    assert!(TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_err());
    wait_lock_count(&config, 0).await;
    let diagnostics = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        diagnostics.contains("migration") && diagnostics.contains("cancelled"),
        "{diagnostics}"
    );
    let postgres_secret = session.postgres_password().expect("postgres secret");
    let s3_secret = session.s3_secret_access_key().expect("S3 secret");
    for secret in [session.jwt_hmac_secret(), &postgres_secret, &s3_secret] {
        assert!(!diagnostics.contains(secret));
    }
    drop(migration_block);
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd45_sigint_during_lock_wait_cancels_without_binding() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let inspection_config = lock_config(isolated_config(&session).await, &session, "signal-lock");
    let proxy = start_fault_proxy(&session).await;
    let mut config = inspection_config.clone();
    config.insert(
        "ORION_DATABASE_URL".to_owned(),
        postgres_connect_url(
            "127.0.0.1",
            &proxy.address.port().to_string(),
            session.postgres_database(),
            session.postgres_user(),
            &session.postgres_password().expect("postgres password"),
        )
        .expect("proxy database URL")
        .as_url(),
    );
    let address = available_address();
    config.insert("ORION_LISTEN".to_owned(), address.to_string());
    let _ = proxy.stall.send_replace(true);
    let process = spawn_server(&config);
    std::thread::sleep(Duration::from_millis(100));
    send_signal(&process, "-INT");
    let output = wait_output(process);
    assert!(!output.status.success());
    assert!(TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_err());
    proxy.stop().await;
    wait_lock_count(&inspection_config, 0).await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd45_sigterm_during_preflight_cancels_and_releases_lock() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = lock_config(
        isolated_config(&session).await,
        &session,
        "signal-preflight",
    );
    seed_readiness(&config).await;
    let proxy = start_s3_fault_proxy(&session).await;
    config.insert(
        "ORION_S3_ENDPOINT".to_owned(),
        format!("http://{}", proxy.address),
    );
    let address = available_address();
    config.insert("ORION_LISTEN".to_owned(), address.to_string());
    config.insert("ORION_SHUTDOWN_TIMEOUT_SECONDS".to_owned(), "1".to_owned());
    let _ = proxy.stall.send_replace(true);
    let process = spawn_server(&config);
    assert!(
        wait_for_migration(&config).await,
        "startup did not finish migration"
    );
    send_signal(&process, "-TERM");
    let output = wait_output_async(process).await;
    assert!(!output.status.success());
    assert!(TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_err());
    wait_lock_count(&config, 0).await;
    proxy.stop().await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd05_sigterm_closes_ws_sse_watchdog_and_database() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = isolated_config(&session).await;
    config.insert("ORION_SHUTDOWN_TIMEOUT_SECONDS".to_owned(), "1".to_owned());
    let (mut process, address) = spawn_at(&config).await;
    wait_healthy(&mut process.0, address);
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("fixture pool");
    let db = OrionDb::new(pool.clone(), SystemClock, RandomIdGenerator);
    let environment_id = unique_id("env-prd05");
    let task = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.clone(),
            idempotency_key: unique_id("idem-prd05"),
            targets: vec!["//app:prd05".to_owned()],
            source: None,
            request_id: unique_id("req-prd05-task"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("task");
    sqlx::query(
        "INSERT INTO build_log_cursors
         (attempt_id, environment_id, status, updated_at)
         VALUES ($1, $2, 'pending', now())",
    )
    .bind(&task.attempt_id)
    .bind(&environment_id)
    .execute(&pool)
    .await
    .expect("log cursor");
    let (worker, task_id, attempt_id, lease_id) =
        open_worker(&session, address, &environment_id).await;
    let worker = service_idle_worker(worker);
    assert_eq!(task_id, task.task_id);
    assert_eq!(attempt_id, task.attempt_id);
    let logs = orion_logs::LogService::new(
        OrionDb::new(pool.clone(), SystemClock, RandomIdGenerator),
        orion_logs::RetryingStore::new(
            orion_logs::AwsS3Store::new(orion_logs::AwsS3Config {
                endpoint: session.rustfs_endpoint().expect("RustFS"),
                bucket: session.s3_bucket().to_owned(),
                access_key_id: session.s3_access_key_id().expect("S3 access key"),
                secret: session.s3_secret_access_key().expect("S3 secret"),
            })
            .expect("S3 store"),
        ),
    );
    for sequence in 1..=128 {
        logs.append_chunk(orion_logs::AppendChunk {
            environment_id: environment_id.clone(),
            attempt_id: attempt_id.clone(),
            worker_id: "worker01".to_owned(),
            lease_id: lease_id.clone(),
            sequence,
            chunk: "x".repeat(16 * 1024),
            now: SystemClock.now(),
        })
        .await
        .expect("history chunk");
    }
    let (mut sse, _initial, sse_resume, sse_paused, sse_proxy) =
        open_gated_sse(&session, address, &environment_id, &attempt_id).await;
    logs.finalize_logs(orion_logs::FinalizeLogs {
        environment_id: environment_id.clone(),
        attempt_id: attempt_id.clone(),
        worker_id: "worker01".to_owned(),
        lease_id,
        now: SystemClock.now(),
    })
    .await
    .expect("finalized history");
    let (mut history, _initial, history_resume, history_paused, history_proxy) =
        open_gated_sse(&session, address, &environment_id, &attempt_id).await;
    assert!(sse_paused.load(std::sync::atomic::Ordering::SeqCst));
    assert!(history_paused.load(std::sync::atomic::Ordering::SeqCst));
    assert!(!worker.is_finished(), "worker closed before SIGTERM");

    let started = tokio::time::Instant::now();
    send_signal(&process, "-TERM");
    let _ = sse_resume.send_replace(true);
    let _ = history_resume.send_replace(true);
    let output = wait_output_async(process).await;
    assert!(output.status.success());
    assert!(started.elapsed() <= Duration::from_secs(2));
    assert!(TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_err());
    tokio::time::timeout(Duration::from_secs(2), worker)
        .await
        .expect("worker close timeout")
        .expect("idle worker");
    let mut sse_body = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), sse.read_to_end(&mut sse_body))
        .await
        .expect("SSE close timeout")
        .expect("SSE close");
    let mut history_body = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(2),
        history.read_to_end(&mut history_body),
    )
    .await
    .expect("history close timeout")
    .expect("history close");
    sse_proxy.abort();
    let _ = sse_proxy.await;
    history_proxy.abort();
    let _ = history_proxy.await;
    wait_lock_count(&config, 0).await;
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd05_sigint_stops_service_and_releases_lock() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = isolated_config(&session).await;
    config.insert("ORION_SHUTDOWN_TIMEOUT_SECONDS".to_owned(), "1".to_owned());
    let (mut process, address) = spawn_at(&config).await;
    wait_healthy(&mut process.0, address);
    send_signal(&process, "-INT");
    let output = wait_output_async(process).await;
    assert!(output.status.success());
    assert!(TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_err());
    wait_lock_count(&config, 0).await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd05_shutdown_deadline_exits_nonzero() {
    let shutdown = orion_server::Shutdown::new(Duration::from_millis(10));
    shutdown.cancel();
    let err = orion_server::close_pool_with_deadline(&shutdown, std::future::pending::<()>())
        .await
        .expect_err("pending close must time out");
    assert_eq!(err.to_string(), "database pool close timed out");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd46_stop_releases_lock_and_replays_only_unexpired_leases() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = isolated_config(&session).await;
    config.insert("ORION_SHUTDOWN_TIMEOUT_SECONDS".to_owned(), "1".to_owned());
    let (mut first, first_address) = spawn_at(&config).await;
    wait_healthy(&mut first.0, first_address);
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("fixture pool");
    let db = OrionDb::new(pool.clone(), SystemClock, RandomIdGenerator);
    let environment_id = unique_id("env-prd46");
    let first_task = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.clone(),
            idempotency_key: unique_id("idem-prd46-active"),
            targets: vec!["//app:active".to_owned()],
            source: None,
            request_id: unique_id("req-prd46-active"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("active task");
    let second_task = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.clone(),
            idempotency_key: unique_id("idem-prd46-expired"),
            targets: vec!["//app:expired".to_owned()],
            source: None,
            request_id: unique_id("req-prd46-expired"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("expired task");
    for attempt_id in [&first_task.attempt_id, &second_task.attempt_id] {
        sqlx::query(
            "INSERT INTO build_log_cursors
             (attempt_id, environment_id, status, updated_at)
             VALUES ($1, $2, 'pending', now())",
        )
        .bind(attempt_id)
        .bind(&environment_id)
        .execute(&pool)
        .await
        .expect("log cursor");
    }
    let (_active_socket, active_task_id, active_attempt_id, active_lease_id) =
        open_worker_with_id(&session, first_address, &environment_id, "worker01").await;
    assert_eq!(active_task_id, first_task.task_id);
    assert_eq!(active_attempt_id, first_task.attempt_id);
    let (_expired_socket, expired_task_id, expired_attempt_id, expired_lease_id) =
        open_worker_with_id(&session, first_address, &environment_id, "worker02").await;
    assert_eq!(expired_task_id, second_task.task_id);
    assert_eq!(expired_attempt_id, second_task.attempt_id);
    let external_session_id = db
        .register_session(RegisterSession {
            environment_id: environment_id.clone(),
            worker_id: "worker03".to_owned(),
            hostname: "worker-host03".to_owned(),
            credential_id: unique_id("cred-prd46-external"),
            request_id: unique_id("req-prd46-external"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("external connected session");
    sqlx::query(
        "UPDATE build_log_cursors
         SET status = 'complete', latest_committed_sequence = 1, manifest_object_key = $3
         WHERE environment_id = $1 AND attempt_id = $2",
    )
    .bind(&environment_id)
    .bind(&expired_attempt_id)
    .bind(format!(
        "{environment_id}/{expired_attempt_id}/log/manifest.json"
    ))
    .execute(&pool)
    .await
    .expect("complete expired log");
    sqlx::query(
        "UPDATE dispatch_leases SET expires_at = now() + interval '500 milliseconds' WHERE lease_id = $1",
    )
    .bind(&expired_lease_id)
    .execute(&pool)
    .await
    .expect("expire during stop");

    send_signal(&first, "-TERM");
    let output = wait_output_async(first).await;
    assert!(output.status.success());
    assert!(TcpStream::connect_timeout(&first_address, Duration::from_millis(100)).is_err());
    wait_lock_count(&config, 0).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    let stopped_status: String =
        sqlx::query_scalar("SELECT status FROM dispatch_leases WHERE lease_id = $1")
            .bind(&expired_lease_id)
            .fetch_one(&pool)
            .await
            .expect("lease after stop");
    assert_eq!(stopped_status, "claimed");
    assert_eq!(
        session_status(&config, &external_session_id).await,
        "connected"
    );

    let (mut second, second_address) = spawn_at(&config).await;
    wait_healthy(&mut second.0, second_address);
    assert_eq!(
        session_status(&config, &external_session_id).await,
        "disconnected"
    );
    let (_replayed_socket, replayed_task_id, replayed_attempt_id, replayed_lease_id) =
        open_worker_with_id(&session, second_address, &environment_id, "worker01").await;
    assert_eq!(replayed_task_id, active_task_id);
    assert_eq!(replayed_attempt_id, active_attempt_id);
    assert_eq!(replayed_lease_id, active_lease_id);
    let mut expired_worker =
        connect_worker_with_id(&session, second_address, &environment_id, "worker02").await;
    let unexpected = tokio::time::timeout(Duration::from_millis(250), expired_worker.next()).await;
    assert!(
        unexpected.is_err(),
        "expired lease replayed: {unexpected:?}"
    );
    let (lease_status, attempt_status): (String, String) = sqlx::query_as(
        "SELECT dispatch_leases.status, build_attempts.status
         FROM dispatch_leases
         JOIN build_attempts ON build_attempts.attempt_id = dispatch_leases.attempt_id
         WHERE dispatch_leases.lease_id = $1",
    )
    .bind(&expired_lease_id)
    .fetch_one(&pool)
    .await
    .expect("expired lease and attempt");
    assert_eq!(lease_status, "expired");
    assert_eq!(attempt_status, "failed");
    let lease_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM dispatch_leases WHERE environment_id = $1")
            .bind(&environment_id)
            .fetch_one(&pool)
            .await
            .expect("lease count");
    assert_eq!(lease_count, 2);
    drop(second);
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd74_ttl_stop_reconnects_without_completing_expired_attempt() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = isolated_config(&session).await;
    config.insert("ORION_SHUTDOWN_TIMEOUT_SECONDS".to_owned(), "1".to_owned());
    let (mut first, first_address) = spawn_at(&config).await;
    wait_healthy(&mut first.0, first_address);
    let pool = orion_db::connect(&config["ORION_DATABASE_URL"])
        .await
        .expect("fixture pool");
    let db = OrionDb::new(pool.clone(), SystemClock, RandomIdGenerator);
    let environment_id = unique_id("env-prd74");
    let submitted = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.clone(),
            idempotency_key: unique_id("idem-prd74"),
            targets: vec!["//app:ttl".to_owned()],
            source: None,
            request_id: unique_id("req-prd74"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("TTL task");
    let (mut worker, task_id, attempt_id, lease_id) =
        open_worker_with_id(&session, first_address, &environment_id, "worker01").await;
    assert_eq!(task_id, submitted.task_id);
    assert_eq!(attempt_id, submitted.attempt_id);
    worker
        .send(Message::Text(
            serde_json::to_string(&WsMessage::Ack {
                namespace: "orion.v1".to_owned(),
                version: 1,
                worker_id: "worker01".to_owned(),
                task_id: task_id.clone(),
                attempt_id: attempt_id.clone(),
                lease_id: lease_id.clone(),
                accepted: true,
            })
            .expect("ack JSON")
            .into(),
        ))
        .await
        .expect("ack task");

    send_signal(&first, "-TERM");
    assert!(wait_output_async(first).await.status.success());
    tokio::time::sleep(Duration::from_secs(61)).await;

    let (mut second, second_address) = spawn_at(&config).await;
    wait_healthy(&mut second.0, second_address);
    let (mut recovered, recovered_task, recovered_attempt, recovered_lease) =
        open_worker_with_id(&session, second_address, &environment_id, "worker01").await;
    assert_eq!(recovered_task, task_id);
    assert_eq!(recovered_attempt, attempt_id);
    assert_ne!(recovered_lease, lease_id);
    recovered
        .send(Message::Text(
            serde_json::to_string(&WsMessage::Complete {
                namespace: "orion.v1".to_owned(),
                version: 1,
                worker_id: "worker01".to_owned(),
                task_id,
                attempt_id: attempt_id.clone(),
                lease_id: lease_id.clone(),
                success: true,
                exit_code: Some(0),
            })
            .expect("stale complete JSON")
            .into(),
        ))
        .await
        .expect("send stale complete");
    let response = tokio::time::timeout(Duration::from_secs(2), recovered.next())
        .await
        .expect("stale completion response timeout")
        .expect("stale completion connection closed")
        .expect("stale completion response");
    assert_eq!(response, Message::Text("stale_lease".to_owned().into()));
    let (lease_status, attempt_status, uncompleted): (String, String, bool) = sqlx::query_as(
        "SELECT dispatch_leases.status, build_attempts.status, build_attempts.completed_at IS NULL
         FROM dispatch_leases
         JOIN build_attempts ON build_attempts.attempt_id = dispatch_leases.attempt_id
         WHERE dispatch_leases.lease_id = $1",
    )
    .bind(&lease_id)
    .fetch_one(&pool)
    .await
    .expect("expired lease and unfinished attempt");
    assert_eq!(lease_status, "expired");
    assert_ne!(attempt_status, "succeeded");
    assert!(uncompleted);
    drop(recovered);
    drop(second);
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd06_secret_files_pool_and_redaction() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = isolated_config(&session).await;
    config.insert("ORION_LISTEN".to_owned(), "127.0.0.1:9".to_owned());
    let mut file_config = child_config(&config);
    let loaded = orion_server::load_config_with_secret_files(
        |name| file_config.get(name).cloned(),
        |path| std::fs::read_to_string(path).ok(),
    )
    .expect("secret file config");
    assert_eq!(loaded.database_max_connections(), 10);
    file_config.insert("ORION_DB_MAX_CONNECTIONS".to_owned(), "2".to_owned());
    config.insert("ORION_DB_MAX_CONNECTIONS".to_owned(), "2".to_owned());
    let loaded = orion_server::load_config_with_secret_files(
        |name| file_config.get(name).cloned(),
        |path| std::fs::read_to_string(path).ok(),
    )
    .expect("pool override");
    assert_eq!(loaded.database_max_connections(), 2);
    let state = AppState::from_config(&loaded).await.expect("pool state");
    assert_eq!(state.production_snapshot().database_max_connections, 2);
    drop(state);
    let compatible = AppState::connect(&config["ORION_DATABASE_URL"], session.jwt_hmac_secret())
        .await
        .expect("compatible AppState");
    assert_eq!(
        compatible.production_snapshot().database_max_connections,
        10
    );
    drop(compatible);
    let (mut process, address) = spawn_at(&config).await;
    wait_healthy(&mut process.0, address);

    for invalid in ["1", "51", "not-a-number"] {
        file_config.insert("ORION_DB_MAX_CONNECTIONS".to_owned(), invalid.to_owned());
        orion_server::load_config_with_secret_files(
            |name| file_config.get(name).cloned(),
            |path| std::fs::read_to_string(path).ok(),
        )
        .expect_err("invalid pool limit");
    }
    file_config.insert(
        "ORION_JWT_HMAC_SECRET_FILE".to_owned(),
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.tmp/test-infra")
            .join(session.run_id())
            .join("secrets/missing")
            .to_string_lossy()
            .into_owned(),
    );
    let missing = orion_server::load_config_with_secret_files(
        |name| file_config.get(name).cloned(),
        |path| std::fs::read_to_string(path).ok(),
    )
    .expect_err("missing secret file");
    let direct = orion_server::load_config_with_secret_files(
        |name| config.get(name).cloned(),
        |path| std::fs::read_to_string(path).ok(),
    )
    .expect_err("direct secret environment");
    let secret = session.jwt_hmac_secret();
    for diagnostics in [missing.to_string(), direct.to_string()] {
        assert!(!diagnostics.contains(secret));
    }
    let invalid_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/test-infra")
        .join(session.run_id())
        .join("secrets/invalid-newline");
    write_secret_file(&invalid_path, "first\nsecond");
    file_config.insert(
        "ORION_JWT_HMAC_SECRET_FILE".to_owned(),
        invalid_path.to_string_lossy().into_owned(),
    );
    let invalid = orion_server::load_config_with_secret_files(
        |name| file_config.get(name).cloned(),
        |path| std::fs::read_to_string(path).ok(),
    )
    .expect_err("multiline secret file");
    assert!(!invalid.to_string().contains(secret));
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd51_restart_rotates_db_and_storage_with_overlap() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = isolated_config(&session).await;
    let old_role = format!("old_{}", session.run_id().replace('-', "_"));
    let old_database_password = format!("rotation-old-db-secret-{}", session.run_id());
    let old_database_url = postgres_connect_url(
        session.postgres_host(),
        session.postgres_port(),
        session.postgres_database(),
        &old_role,
        &old_database_password,
    )
    .expect("old DB URL")
    .as_url();
    let new_role = format!("new_{}", session.run_id().replace('-', "_"));
    let new_database_password = format!("rotation-new-db-secret-{}", session.run_id());
    let new_database_url = postgres_connect_url(
        session.postgres_host(),
        session.postgres_port(),
        session.postgres_database(),
        &new_role,
        &new_database_password,
    )
    .expect("new DB URL")
    .as_url();
    let quoted_admin_role = session.postgres_user().replace('"', "\"\"");
    postgres_exec(
        &session,
        &format!(
            "CREATE ROLE \"{old_role}\" LOGIN PASSWORD '{old_database_password}';\n\
             GRANT \"{quoted_admin_role}\" TO \"{old_role}\";"
        ),
    );
    config.insert("ORION_DATABASE_URL".to_owned(), old_database_url.clone());
    let old_s3_id = format!("orion2-{}-rotation-old", session.run_id());
    let old_s3_secret = format!("rotation-old-storage-secret-{}", session.run_id());
    let new_s3_id = format!("orion2-{}-rotation-new", session.run_id());
    let new_s3_secret = format!("rotation-new-storage-secret-{}", session.run_id());
    bootstrap_storage(&session, &old_s3_id, &old_s3_secret);
    config.insert("ORION_S3_ACCESS_KEY_ID".to_owned(), old_s3_id.clone());
    config.insert(
        "ORION_S3_SECRET_ACCESS_KEY".to_owned(),
        old_s3_secret.clone(),
    );
    seed_readiness(&config).await;
    let old_store = config_store(&config);
    orion_logs::ObjectStore::head_object(&old_store, orion_logs::READINESS_SENTINEL_KEY)
        .await
        .expect("old storage before overlap");
    let mut new_config = config.clone();
    new_config.insert("ORION_S3_ACCESS_KEY_ID".to_owned(), new_s3_id.clone());
    new_config.insert(
        "ORION_S3_SECRET_ACCESS_KEY".to_owned(),
        new_s3_secret.clone(),
    );
    let new_store = config_store(&new_config);
    assert!(
        orion_logs::ObjectStore::head_object(&new_store, orion_logs::READINESS_SENTINEL_KEY)
            .await
            .is_err(),
        "new storage identity must not work before its overlap window"
    );

    postgres_exec(
        &session,
        &format!(
            "CREATE ROLE \"{new_role}\" LOGIN PASSWORD '{new_database_password}';\n\
             GRANT \"{old_role}\" TO \"{new_role}\";"
        ),
    );
    bootstrap_storage(&session, &new_s3_id, &new_s3_secret);
    for url in [&old_database_url, &new_database_url] {
        let pool = orion_db::connect(url)
            .await
            .expect("DB credential during overlap");
        pool.close().await;
    }
    for store in [&old_store, &new_store] {
        orion_logs::ObjectStore::head_object(store, orion_logs::READINESS_SENTINEL_KEY)
            .await
            .expect("storage credential during overlap");
    }

    let (mut old_server, old_address) = spawn_at(&config).await;
    wait_healthy(&mut old_server.0, old_address);
    send_signal(&old_server, "-TERM");
    assert!(wait_output(old_server).status.success());
    new_config.insert("ORION_DATABASE_URL".to_owned(), new_database_url);
    let (mut new_server, new_address) = spawn_at(&new_config).await;
    wait_healthy(&mut new_server.0, new_address);
    let pool = orion_db::connect(&new_config["ORION_DATABASE_URL"])
        .await
        .expect("restarted DB connection");
    let current_user = sqlx::query_scalar::<_, String>("SELECT current_user")
        .fetch_one(&pool)
        .await
        .expect("current DB role");
    assert_eq!(current_user, new_role);
    pool.close().await;
    send_signal(&new_server, "-TERM");
    assert!(wait_output(new_server).status.success());

    postgres_exec(&session, &format!("ALTER ROLE \"{old_role}\" NOLOGIN;"));
    assert!(orion_db::connect(&old_database_url).await.is_err());
    new_config.insert("ORION_DATABASE_URL".to_owned(), old_database_url);
    let address = available_address();
    new_config.insert("ORION_LISTEN".to_owned(), address.to_string());
    let output = wait_output(spawn_server_with_diagnostics(&new_config));
    assert!(!output.status.success());
    let diagnostics = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    for secret in [
        &old_database_password,
        &new_database_password,
        &old_s3_secret,
        &new_s3_secret,
    ] {
        assert!(!diagnostics.contains(secret));
    }
    assert!(TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_err());

    let removed = storage_exec(
        &session,
        &[("ROTATION_ID", &old_s3_id)],
        r#"home=$(mktemp -d)
trap 'rm -rf -- "${home}"' EXIT
export HOME="${home}"
/usr/bin/rc --quiet alias set rotation http://rustfs:9000 "${ORION_TEST_S3_ACCESS_KEY_ID}" "${ORION_TEST_S3_SECRET_ACCESS_KEY}"
/usr/bin/rc --quiet admin user remove rotation "${ROTATION_ID}""#,
    );
    assert!(removed.status.success(), "old storage revocation failed");
    assert!(
        orion_logs::ObjectStore::head_object(&old_store, orion_logs::READINESS_SENTINEL_KEY)
            .await
            .is_err()
    );
    orion_logs::ObjectStore::head_object(&new_store, orion_logs::READINESS_SENTINEL_KEY)
        .await
        .expect("new storage after overlap");
}

async fn task_status(address: SocketAddr, token: &str) -> u16 {
    let mut stream = tokio::net::TcpStream::connect(address)
        .await
        .expect("task status connection");
    let request = format!(
        "GET /v1/tasks/task01 HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nX-Request-Id: req-prd19\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.expect("request");
    let mut response = String::new();
    tokio::time::timeout(Duration::from_secs(3), stream.read_to_string(&mut response))
        .await
        .expect("task status timeout")
        .expect("task status response");
    response
        .split_whitespace()
        .nth(1)
        .expect("HTTP status")
        .parse()
        .expect("numeric HTTP status")
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd19_production_trust_rejects_test_and_invalid_tokens() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = isolated_config(&session).await;
    config.insert("ORION_LISTEN".to_owned(), available_address().to_string());
    let staging_server_config = config.clone();
    let staging_files = child_config(&config);
    let staging_config = orion_server::load_config_with_secret_files(
        |name| staging_files.get(name).cloned(),
        |path| std::fs::read_to_string(path).ok(),
    )
    .expect("staging config");
    let staging = AppState::from_config(&staging_config)
        .await
        .expect("staging state")
        .production_snapshot();
    let production_secret = format!("prd19-production-hmac-secret-{}", session.run_id());
    config.insert(
        "ORION_JWT_HMAC_SECRET".to_owned(),
        production_secret.clone(),
    );
    config.insert(
        "ORION_JWT_ISSUER".to_owned(),
        "https://orion.production.test/issuer".to_owned(),
    );
    config.insert(
        "ORION_JWT_AUDIENCE".to_owned(),
        "orion.v1.production.server".to_owned(),
    );
    let production_files = child_config(&config);
    let production_config = orion_server::load_config_with_secret_files(
        |name| production_files.get(name).cloned(),
        |path| std::fs::read_to_string(path).ok(),
    )
    .expect("production config");
    let production = AppState::from_config(&production_config)
        .await
        .expect("production state")
        .production_snapshot();
    assert_eq!(
        production.jwt_issuer,
        "https://orion.production.test/issuer"
    );
    assert_eq!(production.jwt_audience, "orion.v1.production.server");
    assert_ne!(production.jwt_issuer, staging.jwt_issuer);
    assert_ne!(production.jwt_audience, staging.jwt_audience);
    assert_eq!(production.jwt_hmac_secret_bytes, production_secret.len());
    assert_eq!(
        staging.jwt_hmac_secret_bytes,
        session.jwt_hmac_secret().len()
    );

    let valid = claims(
        "https://orion.production.test/issuer",
        "orion.v1.production.server",
        "env-prd19",
        "service01",
        "task.read",
    );
    let valid_token = encode_test_jwt(&production_secret, &valid).expect("valid token");
    let staging_claims = claims(
        &staging.jwt_issuer,
        &staging.jwt_audience,
        "env-prd19-staging",
        "service01",
        "task.read",
    );
    let staging_token =
        encode_test_jwt(session.jwt_hmac_secret(), &staging_claims).expect("staging token");
    let (mut process, address) = spawn_at(&config).await;
    wait_healthy(&mut process.0, address);
    assert_eq!(task_status(address, &valid_token).await, 404);
    assert_eq!(task_status(address, &staging_token).await, 401);
    let wrong_hmac = encode_test_jwt(session.jwt_hmac_secret(), &valid).expect("wrong HMAC");
    assert_eq!(task_status(address, &wrong_hmac).await, 401);
    for (issuer, audience, scope, expiry) in [
        (
            "https://orion.test/issuer",
            "orion.v1.production.server",
            "task.read",
            valid.exp,
        ),
        (
            "https://orion.production.test/issuer",
            "orion.v1.staging.server",
            "task.read",
            valid.exp,
        ),
        (
            "https://orion.production.test/issuer",
            "orion.v1.production.server",
            "runner.connect",
            valid.exp,
        ),
        (
            "https://orion.production.test/issuer",
            "orion.v1.production.server",
            "task.read",
            valid.nbf,
        ),
    ] {
        let mut invalid = valid.clone();
        invalid.iss = issuer.to_owned();
        invalid.aud = vec![audience.to_owned()];
        invalid.scope = scope.to_owned();
        invalid.exp = expiry;
        invalid.jti = unique_id("jti-prd19");
        let token = encode_test_jwt(&production_secret, &invalid).expect("invalid token fixture");
        assert_eq!(task_status(address, &token).await, 401);
    }

    send_signal(&process, "-TERM");
    assert!(wait_output(process).status.success());

    let (mut staging_process, staging_address) = spawn_at(&staging_server_config).await;
    wait_healthy(&mut staging_process.0, staging_address);
    assert_eq!(task_status(staging_address, &valid_token).await, 401);
    send_signal(&staging_process, "-TERM");
    assert!(wait_output(staging_process).status.success());
}

fn encode_key_id(secret: &str, claims: &JwtClaims, key_id: &str) -> String {
    let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256);
    header.kid = Some(key_id.to_owned());
    jsonwebtoken::encode(
        &header,
        claims,
        &jsonwebtoken::EncodingKey::from_secret(secret.as_bytes()),
    )
    .expect("key ID token")
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn prd52_key_ring_overlap_and_restart_revocation() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = isolated_config(&session).await;
    let previous_secret = format!("prd52-previous-hmac-secret-{}", session.run_id());
    let previous_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/test-infra")
        .join(session.run_id())
        .join("secrets/jwt-previous");
    write_secret_file(&previous_path, &previous_secret);
    config.insert(
        "ORION_JWT_PREVIOUS_KEY_ID".to_owned(),
        "staging-previous".to_owned(),
    );
    config.insert(
        "ORION_JWT_PREVIOUS_HMAC_SECRET_FILE".to_owned(),
        previous_path.to_string_lossy().into_owned(),
    );
    config.insert("ORION_LISTEN".to_owned(), available_address().to_string());
    let files = child_config(&config);
    let loaded = orion_server::load_config_with_secret_files(
        |name| files.get(name).cloned(),
        |path| std::fs::read_to_string(path).ok(),
    )
    .expect("key ring config");
    assert_eq!(
        loaded.jwt_key_ids(),
        (Some("staging-current"), Some("staging-previous"))
    );

    let valid = claims(
        "https://orion.staging.test/issuer",
        "orion.v1.staging.server",
        "env-prd52",
        "service01",
        "task.read",
    );
    let current = encode_key_id(session.jwt_hmac_secret(), &valid, "staging-current");
    let previous = encode_key_id(&previous_secret, &valid, "staging-previous");
    let unknown = encode_key_id(session.jwt_hmac_secret(), &valid, "unknown");
    let without_key_id = encode_test_jwt(session.jwt_hmac_secret(), &valid).expect("legacy token");
    let (mut process, address) = spawn_at(&config).await;
    wait_healthy(&mut process.0, address);
    assert_eq!(task_status(address, &current).await, 404);
    assert_eq!(task_status(address, &previous).await, 404);
    assert_eq!(task_status(address, &without_key_id).await, 404);
    assert_eq!(task_status(address, &unknown).await, 401);
    send_signal(&process, "-TERM");
    assert!(wait_output(process).status.success());

    config.remove("ORION_JWT_PREVIOUS_KEY_ID");
    config.remove("ORION_JWT_PREVIOUS_HMAC_SECRET_FILE");
    let (mut restarted, restarted_address) = spawn_at(&config).await;
    wait_healthy(&mut restarted.0, restarted_address);
    assert_eq!(task_status(restarted_address, &current).await, 404);
    assert_eq!(task_status(restarted_address, &previous).await, 401);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn o2_gcs04_from_config_reports_gcs_in_production_snapshot() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = isolated_config(&session).await;
    config.retain(|key, _| {
        !key.starts_with("ORION_S3_")
            && !key.starts_with("GOOGLE_")
            && !key.starts_with("GCE_METADATA_")
    });
    config.insert("ORION_LISTEN".to_owned(), available_address().to_string());
    config.insert("ORION_OBJECT_STORE".to_owned(), "gcs".to_owned());
    config.insert(
        "ORION_GCS_BUCKET".to_owned(),
        format!("orion2-snapshot-{}", session.run_id().to_ascii_lowercase()),
    );
    let loaded = orion_server::load_config(|name| config.get(name).cloned()).expect("gcs config");
    let state = AppState::from_config(&loaded)
        .await
        .expect("gcs production state");
    let snapshot = state.production_snapshot();
    assert_eq!(snapshot.object_store, "Gcs");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn o2_gcs03_process_startup_rejects_arbitrary_s3_prefix_before_bind() {
    let session = InfraSession::from_env().expect("test infra");
    let _lock = PROCESS_DB_LOCK.lock().await;
    let mut config = isolated_config(&session).await;
    config.retain(|key, _| {
        !key.starts_with("ORION_S3_")
            && !key.starts_with("GOOGLE_")
            && !key.starts_with("GCE_METADATA_")
    });
    let canary = "orion-s3-custom-secret-canary-999";
    config.insert("ORION_LISTEN".to_owned(), available_address().to_string());
    config.insert("ORION_OBJECT_STORE".to_owned(), "gcs".to_owned());
    config.insert(
        "ORION_GCS_BUCKET".to_owned(),
        format!("orion2-startup-{}", session.run_id().to_ascii_lowercase()),
    );
    config.insert("ORION_S3_CUSTOM_EXTRA".to_owned(), canary.to_owned());

    let mut command = Command::new(server_binary());
    let process = command
        .env_clear()
        .envs(child_config(&config))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rejected gcs configuration");
    let output = wait_output(TestProcess(process));
    assert!(
        !output.status.success(),
        "server must fail closed before bind when ORION_S3_* is set in gcs mode"
    );
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        combined.contains("ORION_S3_CUSTOM_EXTRA"),
        "startup diagnostic must name rejected variable: {combined}"
    );
    assert!(
        !combined.contains(canary),
        "startup diagnostic must not echo forbidden variable value: {combined}"
    );
}
