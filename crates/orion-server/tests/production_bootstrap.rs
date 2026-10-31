use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use orion_contracts::{JwtClaims, SERVER_HTTP_JWT_POLICY, SERVER_RUNNER_JWT_POLICY, WsMessage};
use orion_db::{Clock, OrionDb, RandomIdGenerator, SubmitTask, SystemClock};
use orion_server::AppState;
use orion_test_support::{InfraSession, encode_test_jwt};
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
        .stderr(Stdio::inherit());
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

async fn async_health(address: SocketAddr) -> std::io::Result<String> {
    let mut stream = tokio::net::TcpStream::connect(address).await?;
    stream
        .write_all(b"GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .await?;
    let mut response = String::new();
    stream.read_to_string(&mut response).await?;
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

fn spawn_at(config: &HashMap<String, String>) -> (TestProcess, SocketAddr) {
    let address = available_address();
    let mut config = config.clone();
    config.insert("ORION_LISTEN".to_owned(), address.to_string());
    (spawn_server(&config), address)
}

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
    let (mut process, address) = spawn_at(&config);
    let response = wait_healthy(&mut process.0, address);
    assert!(response.starts_with("HTTP/1.1 200"));
    assert_eq!(schema_version(&config).await, 2);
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

    let (mut process, address) = spawn_at(&config);
    let response = wait_healthy(&mut process.0, address);
    assert!(response.starts_with("HTTP/1.1 200"));
    assert_eq!(schema_version(&config).await, 2);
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

    let (process, address) = spawn_at(&config);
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
    let (process, address) = spawn_at(&config);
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
    let claims = claims(
        SERVER_RUNNER_JWT_POLICY.iss,
        SERVER_RUNNER_JWT_POLICY.aud,
        environment_id,
        "worker01",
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
        worker_id: "worker01".to_owned(),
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

async fn open_sse(
    session: &InfraSession,
    address: SocketAddr,
    environment_id: &str,
    attempt_id: &str,
) -> (tokio::net::TcpStream, Vec<u8>) {
    let claims = claims(
        SERVER_HTTP_JWT_POLICY.iss,
        SERVER_HTTP_JWT_POLICY.aud,
        environment_id,
        "service01",
        "log.read",
    );
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("SSE token");
    let mut stream = tokio::net::TcpStream::connect(address)
        .await
        .expect("SSE connection");
    let request = format!(
        "GET /v1/attempts/{attempt_id}/logs HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nX-Request-Id: {}\r\n\r\n",
        unique_id("req-prd21-sse")
    );
    stream
        .write_all(request.as_bytes())
        .await
        .expect("SSE request");
    let mut response = Vec::new();
    let mut buffer = [0_u8; 1024];
    while !response.windows(4).any(|window| window == b"\r\n\r\n") {
        let read = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buffer))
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

type GatedSse = (
    tokio::net::TcpStream,
    Vec<u8>,
    tokio::sync::watch::Sender<bool>,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
    tokio::task::JoinHandle<()>,
);

async fn open_gated_sse(
    session: &InfraSession,
    upstream: SocketAddr,
    environment_id: &str,
    attempt_id: &str,
) -> GatedSse {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("SSE proxy listener");
    let proxy = listener.local_addr().expect("SSE proxy address");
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
            environment_id: environment_id.clone(),
            idempotency_key: unique_id("idem-prd21"),
            targets: vec!["//app:prd21".to_owned()],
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
    let (mut worker, task_id, attempt_id, lease_id) =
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
    sqlx::query(
        "UPDATE dispatch_leases SET expires_at = now() - interval '1 second' WHERE lease_id = $1",
    )
    .bind(&lease_id)
    .execute(&pool)
    .await
    .expect("expire lease before cancellation");

    let cancel_started = tokio::time::Instant::now();
    shutdown.cancel();
    shutdown.cancel();
    let _ = sse_resume.send(true);
    let _ = history_resume.send(true);
    tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .expect("serve did not stop within the configured bound")
        .expect("serve task")
        .expect("serve result");
    assert!(cancel_started.elapsed() <= Duration::from_millis(1500));
    assert!(TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_err());
    let worker_end = tokio::time::timeout(Duration::from_secs(2), worker.next())
        .await
        .expect("worker did not close");
    assert!(matches!(
        worker_end,
        Some(Ok(Message::Close(_))) | Some(Err(_)) | None
    ));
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
