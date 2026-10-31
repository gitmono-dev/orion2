use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

use orion_server::AppState;
use orion_test_support::InfraSession;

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
