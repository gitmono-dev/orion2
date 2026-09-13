use orion_db::connect;
use orion_test_support::{InfraSession, postgres_connect_url};
use sqlx::PgPool;
use tokio::sync::Mutex;

const SCHEMA_V1: &str = include_str!("../migrations/0001_schema_v1.sql");
const SCHEMA_V2: &str = include_str!("../migrations/0002_forward_worker_protocol.sql");
const TS: &str = "2026-09-13T00:00:00Z";
const ENV_ID: &str = "env-forward-01";
const SESSION_ID: &str = "sess-00000000000000000000000000000001";
const EVENT_ID: &str = "evt-00000000000000000000000000000001";
const IMAGE_ID: &str = "img-00000000000000000000000000000001";
const DIGEST: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000000";
static TEST_LOCK: Mutex<()> = Mutex::const_new(());

fn forward_db_name(run_id: &str) -> String {
    let stripped: String = run_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let mut name = format!("orion2fwd{stripped}");
    name.truncate(63);
    assert!(
        name.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
        "forward database name must be [a-z0-9_]"
    );
    name
}

struct ForwardDb {
    admin_url: String,
    name: String,
}

impl Drop for ForwardDb {
    fn drop(&mut self) {
        let admin_url = self.admin_url.clone();
        let name = self.name.clone();
        let _ = std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            rt.block_on(async {
                if let Ok(pool) = connect(&admin_url).await {
                    let drop = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
                    let _ = sqlx::query(&drop).execute(&pool).await;
                    pool.close().await;
                }
            });
        })
        .join();
    }
}

async fn terminate_and_drop(admin: &PgPool, name: &str) {
    sqlx::query(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
         WHERE datname = $1 AND pid <> pg_backend_pid()",
    )
    .bind(name)
    .execute(admin)
    .await
    .expect("terminate leftover sessions");
    let drop = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
    sqlx::query(&drop)
        .execute(admin)
        .await
        .expect("drop leftover forward database");
}

async fn admin_pool(session: &InfraSession) -> PgPool {
    let url = session
        .postgres_connect_url()
        .expect("postgres connect url");
    connect(&url.as_url())
        .await
        .expect("connect to primary postgres")
}

async fn open_named(session: &InfraSession, database: &str) -> PgPool {
    let url = postgres_connect_url(
        session.postgres_host(),
        session.postgres_port(),
        database,
        session.postgres_user(),
        &session.postgres_password().expect("password"),
    )
    .expect("forward connect url");
    connect(&url.as_url())
        .await
        .expect("connect to named database")
}

async fn create_forward_db(session: &InfraSession) -> (ForwardDb, PgPool, PgPool) {
    let name = forward_db_name(session.run_id());
    assert_ne!(name, session.postgres_database());
    let admin_url = session
        .postgres_connect_url()
        .expect("postgres connect url")
        .as_url();
    let admin = admin_pool(session).await;
    terminate_and_drop(&admin, &name).await;
    let create = format!("CREATE DATABASE {name}");
    sqlx::query(&create)
        .execute(&admin)
        .await
        .expect("create forward database");
    let guard = ForwardDb {
        admin_url,
        name: name.clone(),
    };
    let pool = open_named(session, &name).await;
    (guard, admin, pool)
}

async fn apply_sql(pool: &PgPool, sql: &str) {
    sqlx::raw_sql(sql)
        .execute(pool)
        .await
        .expect("apply sql file");
}

async fn seed_v1_rows(pool: &PgPool) {
    sqlx::query(
        "INSERT INTO environments (environment_id, created_at)
         VALUES ($1, $2::timestamptz)",
    )
    .bind(ENV_ID)
    .bind(TS)
    .execute(pool)
    .await
    .expect("environment");
    sqlx::query(
        "INSERT INTO worker_sessions (
            session_id, environment_id, worker_id, hostname, credential_id,
            status, last_seen_at, connected_at
         ) VALUES (
            $1, $2, 'fwd-worker-01', 'fwd-host-01', 'cred-forward-01',
            'connected', $3::timestamptz, $3::timestamptz
         )",
    )
    .bind(SESSION_ID)
    .bind(ENV_ID)
    .bind(TS)
    .execute(pool)
    .await
    .expect("session");
    sqlx::query(
        "INSERT INTO lifecycle_events (
            event_id, environment_id, task_id, attempt_id, event_type, payload, created_at
         ) VALUES (
            $1, $2, NULL, NULL, 'image.registered',
            jsonb_build_object('image_id', $3::text, 'digest', $4::text),
            $5::timestamptz
         )",
    )
    .bind(EVENT_ID)
    .bind(ENV_ID)
    .bind(IMAGE_ID)
    .bind(DIGEST)
    .bind(TS)
    .execute(pool)
    .await
    .expect("lifecycle");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn forward_upgrade_keeps_seeded_rows_and_sets_protocol() {
    let _lock = TEST_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra must be ready");
    let (guard, admin, pool) = create_forward_db(&session).await;
    apply_sql(&pool, SCHEMA_V1).await;
    seed_v1_rows(&pool).await;
    apply_sql(&pool, SCHEMA_V2).await;

    let protocol: String =
        sqlx::query_scalar("SELECT protocol FROM worker_sessions WHERE session_id = $1")
            .bind(SESSION_ID)
            .fetch_one(&pool)
            .await
            .expect("protocol");
    assert_eq!(protocol, "orion.v1");
    let env: i64 =
        sqlx::query_scalar("SELECT count(*) FROM environments WHERE environment_id = $1")
            .bind(ENV_ID)
            .fetch_one(&pool)
            .await
            .expect("env");
    assert_eq!(env, 1);
    let event: String =
        sqlx::query_scalar("SELECT event_type FROM lifecycle_events WHERE event_id = $1")
            .bind(EVENT_ID)
            .fetch_one(&pool)
            .await
            .expect("event");
    assert_eq!(event, "image.registered");
    let index: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_indexes
         WHERE schemaname = 'public'
           AND indexname = 'idx_lifecycle_events_type_created'",
    )
    .fetch_one(&pool)
    .await
    .expect("index");
    assert_eq!(index, 1);

    pool.close().await;
    drop(guard);
    let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_database WHERE datname = $1")
        .bind(forward_db_name(session.run_id()))
        .fetch_one(&admin)
        .await
        .expect("dropped");
    assert_eq!(remaining, 0);
    admin.close().await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn forward_database_name_differs_from_primary_and_is_dropped() {
    let _lock = TEST_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra must be ready");
    let name = forward_db_name(session.run_id());
    assert_ne!(name, session.postgres_database());
    assert!(name.starts_with("orion2fwd"));
    assert!(name.len() <= 63);
    let (guard, admin, pool) = create_forward_db(&session).await;
    apply_sql(&pool, SCHEMA_V1).await;
    apply_sql(&pool, SCHEMA_V2).await;
    let exists: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_database WHERE datname = $1")
        .bind(&name)
        .fetch_one(&admin)
        .await
        .expect("exists");
    assert_eq!(exists, 1);
    pool.close().await;
    drop(guard);
    let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_database WHERE datname = $1")
        .bind(&name)
        .fetch_one(&admin)
        .await
        .expect("dropped");
    assert_eq!(remaining, 0);
    admin.close().await;
}
