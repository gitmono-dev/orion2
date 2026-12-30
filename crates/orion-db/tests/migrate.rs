use std::sync::atomic::{AtomicU64, Ordering};

use orion_db::{connect, migrate};
use orion_test_support::InfraSession;
use sqlx::PgPool;
use tokio::sync::OnceCell;

const FORBIDDEN_TABLES: &[&str] = &[
    "orion_tasks",
    "build_events",
    "build_targets",
    "target_build_status",
    "target_state_histories",
    "orion_vm_image",
];

const EXPECTED_TABLES: &[&str] = &[
    "_sqlx_migrations",
    "audit_events",
    "build_attempts",
    "build_log_cursors",
    "ci_callback_outbox",
    "cl_head_watermarks",
    "dispatch_leases",
    "environments",
    "lifecycle_events",
    "target_statuses",
    "targets",
    "tasks",
    "vm_images",
    "webhook_replay_events",
    "worker_sessions",
];

const DIGEST_HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const TS: &str = "2026-09-13T00:00:00Z";

static MIGRATED: OnceCell<()> = OnceCell::const_new();
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn unique(prefix: &str) -> String {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    format!("pt02{prefix}{n:06}{nanos}")
}

async fn ensure_migrated() {
    MIGRATED
        .get_or_init(|| async {
            let session = InfraSession::from_env().expect("test infra must be ready");
            let pool = open_pool(&session).await;
            migrate(&pool).await.expect("apply schema v1 and v2");
            pool.close().await;
        })
        .await;
}

async fn open_pool(session: &InfraSession) -> PgPool {
    let url = session
        .postgres_connect_url()
        .expect("postgres connect url");
    connect(&url.as_url())
        .await
        .expect("connect to test postgres")
}

async fn migrated_pool() -> PgPool {
    ensure_migrated().await;
    let session = InfraSession::from_env().expect("test infra must be ready");
    open_pool(&session).await
}

fn db_code(err: &sqlx::Error) -> Option<String> {
    match err {
        sqlx::Error::Database(db) => db.code().map(|code| code.to_string()),
        _ => None,
    }
}

fn assert_sqlstate(err: &sqlx::Error, expected: &str, context: &str) {
    let actual = db_code(err).unwrap_or_else(|| format!("{err}"));
    assert_eq!(
        actual, expected,
        "{context}: expected SQLSTATE {expected}, got {actual} ({err})"
    );
}

async fn insert_environment(pool: &PgPool, environment_id: &str) {
    sqlx::query(
        "INSERT INTO environments (environment_id, created_at) VALUES ($1, $2::timestamptz)",
    )
    .bind(environment_id)
    .bind(TS)
    .execute(pool)
    .await
    .expect("insert environment");
}

async fn insert_task(pool: &PgPool, environment_id: &str, task_id: &str) {
    sqlx::query(
        "INSERT INTO tasks (
            task_id, environment_id, idempotency_key, status, request_targets, created_at, updated_at
        ) VALUES ($1, $2, $3, 'accepted', '[]'::jsonb, $4::timestamptz, $4::timestamptz)",
    )
    .bind(task_id)
    .bind(environment_id)
    .bind(unique("idem"))
    .bind(TS)
    .execute(pool)
    .await
    .expect("insert task");
}

#[test]
fn schema_sql_does_not_seed_environments_or_create_mega_tables() {
    let sql = include_str!("../migrations/0001_schema_v1.sql");
    let lowered = sql.to_ascii_lowercase();
    assert!(
        !lowered.contains("insert into environments"),
        "0001 must not seed environments"
    );
    for name in FORBIDDEN_TABLES {
        assert!(
            !lowered.contains(&format!("create table {name}")),
            "0001 must not create Mega table {name}"
        );
        assert!(
            !lowered.contains(&format!("create table public.{name}")),
            "0001 must not create Mega table public.{name}"
        );
    }
    assert!(
        sql.contains("ALTER TABLE build_attempts"),
        "circular lease FK must be added after both tables exist"
    );
    assert!(
        sql.contains("build_attempts_lease_fk"),
        "named circular FK build_attempts_lease_fk is required"
    );
    assert!(
        sql.contains("substr(digest, 8)"),
        "vm_images.object_key CHECK must use substr(digest, 8)"
    );
    let sql2 = include_str!("../migrations/0002_forward_worker_protocol.sql");
    let lowered2 = sql2.to_ascii_lowercase();
    assert!(!lowered2.contains("insert into"), "0002 must not seed rows");
    assert!(
        lowered2.contains("add column protocol"),
        "0002 must add worker_sessions.protocol"
    );
    assert!(
        sql2.contains("idx_lifecycle_events_type_created"),
        "0002 must add idx_lifecycle_events_type_created"
    );
    let sql3 = include_str!("../migrations/0003_source_binding.sql");
    let lowered3 = sql3.to_ascii_lowercase();
    assert!(!lowered3.contains("insert into"), "0003 must not seed rows");
    assert!(
        lowered3.contains("tasks_source_pair_check"),
        "0003 must add tasks_source_pair_check"
    );
    assert!(
        sql3.contains("idx_tasks_env_cl_created"),
        "0003 must add idx_tasks_env_cl_created"
    );
    assert!(
        sql3.contains("idx_tasks_env_repo_commit_created"),
        "0003 must add idx_tasks_env_repo_commit_created"
    );
    let sql4 = include_str!("../migrations/0004_cl_ci_bridge.sql");
    let lowered4 = sql4.to_ascii_lowercase();
    assert!(!lowered4.contains("insert into"), "0004 must not seed rows");
    assert!(
        sql4.contains("cl_head_watermarks"),
        "0004 must create cl_head_watermarks"
    );
    assert!(
        sql4.contains("webhook_replay_events"),
        "0004 must create webhook_replay_events"
    );
    assert!(
        sql4.contains("ci_callback_outbox"),
        "0004 must create ci_callback_outbox"
    );
    assert!(
        sql4.contains("build_attempts_ci_gen_seq"),
        "0004 must create build_attempts_ci_gen_seq"
    );
    let sql5 = include_str!("../migrations/0005_ci_outbox_payload.sql");
    let lowered5 = sql5.to_ascii_lowercase();
    assert!(!lowered5.contains("insert into"), "0005 must not seed rows");
    assert!(
        sql5.contains("payload_json"),
        "0005 must add ci_callback_outbox.payload_json"
    );
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn migrate_applies_to_empty_public_schema() {
    let pool = migrated_pool().await;
    let versions: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&pool)
            .await
            .expect("sqlx migration versions");
    assert_eq!(versions, vec![1, 2, 3, 4, 5, 6]);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn inventory_table_set_matches_and_forbidden_names_are_absent() {
    let pool = migrated_pool().await;
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT tablename FROM pg_tables WHERE schemaname = 'public' ORDER BY tablename",
    )
    .fetch_all(&pool)
    .await
    .expect("list tables");
    assert_eq!(tables, EXPECTED_TABLES);

    let forbidden: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_tables WHERE schemaname = 'public' AND tablename IN (
            'orion_tasks', 'build_events', 'build_targets',
            'target_build_status', 'target_state_histories', 'orion_vm_image'
        )",
    )
    .fetch_one(&pool)
    .await
    .expect("count forbidden tables");
    assert_eq!(forbidden, 0);

    let log_columns: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns
         WHERE table_schema = 'public'
           AND column_name IN ('log_output', 'log_output_file', 'chunk', 'body')",
    )
    .fetch_one(&pool)
    .await
    .expect("log content columns");
    assert_eq!(log_columns, 0, "log content columns must not exist");

    let lease_fk: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_constraint WHERE conname = 'build_attempts_lease_fk'",
    )
    .fetch_one(&pool)
    .await
    .expect("circular FK");
    assert_eq!(lease_fk, 1);

    let protocol: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns
         WHERE table_schema = 'public'
           AND table_name = 'worker_sessions'
           AND column_name = 'protocol'",
    )
    .fetch_one(&pool)
    .await
    .expect("protocol column");
    assert_eq!(protocol, 1);

    let index: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_indexes
         WHERE schemaname = 'public'
           AND indexname = 'idx_lifecycle_events_type_created'",
    )
    .fetch_one(&pool)
    .await
    .expect("lifecycle type index");
    assert_eq!(index, 1);

    let source_cols: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns
         WHERE table_schema = 'public'
           AND table_name = 'tasks'
           AND column_name IN ('repo_path', 'commit_sha', 'cl_link', 'ref_name')",
    )
    .fetch_one(&pool)
    .await
    .expect("source columns");
    assert_eq!(source_cols, 4);

    let source_indexes: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_indexes
         WHERE schemaname = 'public'
           AND indexname IN ('idx_tasks_env_cl_created', 'idx_tasks_env_repo_commit_created')",
    )
    .fetch_one(&pool)
    .await
    .expect("source indexes");
    assert_eq!(source_indexes, 2);

    let v4_task_cols: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns
         WHERE table_schema = 'public'
           AND table_name = 'tasks'
           AND column_name IN ('idempotency_namespace', 'cl_head_revision')",
    )
    .fetch_one(&pool)
    .await
    .expect("v4 task columns");
    assert_eq!(v4_task_cols, 2);

    let v4_attempt_cols: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns
         WHERE table_schema = 'public'
           AND table_name = 'build_attempts'
           AND column_name IN ('idempotency_key', 'ci_generation')",
    )
    .fetch_one(&pool)
    .await
    .expect("v4 attempt columns");
    assert_eq!(v4_attempt_cols, 2);

    let v4_indexes: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_indexes
         WHERE schemaname = 'public'
           AND indexname IN (
               'idx_tasks_env_cl_active_rev',
               'idx_build_attempts_task_idempotency',
               'idx_webhook_replay_events_expires_at',
               'idx_ci_callback_outbox_due',
               'idx_ci_callback_outbox_env_dead_letter'
           )",
    )
    .fetch_one(&pool)
    .await
    .expect("v4 indexes");
    assert_eq!(v4_indexes, 5);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn child_insert_without_environment_fails_and_with_environment_succeeds() {
    let pool = migrated_pool().await;
    let environment_id = unique("env");
    let task_id = unique("task");
    let session_id = unique("sess");

    let missing_task = sqlx::query(
        "INSERT INTO tasks (
            task_id, environment_id, idempotency_key, status, request_targets, created_at, updated_at
        ) VALUES ($1, $2, $3, 'accepted', '[]'::jsonb, $4::timestamptz, $4::timestamptz)",
    )
    .bind(&task_id)
    .bind(&environment_id)
    .bind(unique("idem"))
    .bind(TS)
    .execute(&pool)
    .await
    .expect_err("task without environment");
    assert_sqlstate(&missing_task, "23503", "tasks FK without environment");

    let missing_session = sqlx::query(
        "INSERT INTO worker_sessions (
            session_id, environment_id, worker_id, hostname, credential_id, status, last_seen_at, connected_at
        ) VALUES ($1, $2, 'worker01', 'host01', 'cred01', 'connected', $3::timestamptz, $3::timestamptz)",
    )
    .bind(&session_id)
    .bind(&environment_id)
    .bind(TS)
    .execute(&pool)
    .await
    .expect_err("session without environment");
    assert_sqlstate(
        &missing_session,
        "23503",
        "worker_sessions FK without environment",
    );

    insert_environment(&pool, &environment_id).await;
    insert_task(&pool, &environment_id, &task_id).await;
    sqlx::query(
        "INSERT INTO worker_sessions (
            session_id, environment_id, worker_id, hostname, credential_id, status, last_seen_at, connected_at
        ) VALUES ($1, $2, 'worker01', 'host01', 'cred01', 'connected', $3::timestamptz, $3::timestamptz)",
    )
    .bind(&session_id)
    .bind(&environment_id)
    .bind(TS)
    .execute(&pool)
    .await
    .expect("session with environment");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn illegal_digest_and_object_key_are_rejected() {
    let pool = migrated_pool().await;
    let environment_id = unique("env");
    let image_id = unique("img");
    insert_environment(&pool, &environment_id).await;

    let object_key = format!("environment/{environment_id}/image/{image_id}/sha256/{DIGEST_HEX}");
    let digest = format!("sha256:{DIGEST_HEX}");

    let illegal_digest = sqlx::query(
        "INSERT INTO vm_images (
            image_id, environment_id, digest, object_key, enabled, created_at
        ) VALUES ($1, $2, $3, $4, false, $5::timestamptz)",
    )
    .bind(&image_id)
    .bind(&environment_id)
    .bind("sha256:NOT-A-DIGEST")
    .bind(&object_key)
    .bind(TS)
    .execute(&pool)
    .await
    .expect_err("illegal digest");
    assert_sqlstate(&illegal_digest, "23514", "illegal digest CHECK");

    let wrong_key = format!("environment/{environment_id}/image/{image_id}/sha256/deadbeef");
    let illegal_key = sqlx::query(
        "INSERT INTO vm_images (
            image_id, environment_id, digest, object_key, enabled, created_at
        ) VALUES ($1, $2, $3, $4, false, $5::timestamptz)",
    )
    .bind(&image_id)
    .bind(&environment_id)
    .bind(&digest)
    .bind(&wrong_key)
    .bind(TS)
    .execute(&pool)
    .await
    .expect_err("wrong object_key");
    assert_sqlstate(&illegal_key, "23514", "object_key CHECK");

    sqlx::query(
        "INSERT INTO vm_images (
            image_id, environment_id, digest, object_key, enabled, created_at
        ) VALUES ($1, $2, $3, $4, false, $5::timestamptz)",
    )
    .bind(&image_id)
    .bind(&environment_id)
    .bind(&digest)
    .bind(&object_key)
    .bind(TS)
    .execute(&pool)
    .await
    .expect("legal image row");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn null_environment_digest_and_object_key_are_rejected() {
    let pool = migrated_pool().await;
    let environment_id = unique("env");
    let task_id = unique("task");
    let image_id = unique("img");
    insert_environment(&pool, &environment_id).await;

    let null_env = sqlx::query(
        "INSERT INTO tasks (
            task_id, environment_id, idempotency_key, status, request_targets, created_at, updated_at
        ) VALUES ($1, NULL, $2, 'accepted', '[]'::jsonb, $3::timestamptz, $3::timestamptz)",
    )
    .bind(&task_id)
    .bind(unique("idem"))
    .bind(TS)
    .execute(&pool)
    .await
    .expect_err("NULL environment_id");
    assert_sqlstate(&null_env, "23502", "tasks.environment_id NOT NULL");

    let digest = format!("sha256:{DIGEST_HEX}");
    let object_key = format!("environment/{environment_id}/image/{image_id}/sha256/{DIGEST_HEX}");

    let null_digest = sqlx::query(
        "INSERT INTO vm_images (
            image_id, environment_id, digest, object_key, enabled, created_at
        ) VALUES ($1, $2, NULL, $3, false, $4::timestamptz)",
    )
    .bind(&image_id)
    .bind(&environment_id)
    .bind(&object_key)
    .bind(TS)
    .execute(&pool)
    .await
    .expect_err("NULL digest");
    assert_sqlstate(&null_digest, "23502", "vm_images.digest NOT NULL");

    let null_object_key = sqlx::query(
        "INSERT INTO vm_images (
            image_id, environment_id, digest, object_key, enabled, created_at
        ) VALUES ($1, $2, $3, NULL, false, $4::timestamptz)",
    )
    .bind(unique("img"))
    .bind(&environment_id)
    .bind(&digest)
    .bind(TS)
    .execute(&pool)
    .await
    .expect_err("NULL object_key");
    assert_sqlstate(&null_object_key, "23502", "vm_images.object_key NOT NULL");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn lifecycle_fk_rejects_missing_task_and_duplicate_target_path_fails() {
    let pool = migrated_pool().await;
    let environment_id = unique("env");
    let task_id = unique("task");
    let missing_task = unique("task");
    insert_environment(&pool, &environment_id).await;
    insert_task(&pool, &environment_id, &task_id).await;

    let missing_lifecycle = sqlx::query(
        "INSERT INTO lifecycle_events (
            event_id, environment_id, task_id, attempt_id, event_type, payload, created_at
        ) VALUES ($1, $2, $3, NULL, 'task.accepted', '{}'::jsonb, $4::timestamptz)",
    )
    .bind(unique("evt"))
    .bind(&environment_id)
    .bind(&missing_task)
    .bind(TS)
    .execute(&pool)
    .await
    .expect_err("lifecycle FK to missing task");
    assert_sqlstate(&missing_lifecycle, "23503", "lifecycle_events.task_fk");

    sqlx::query(
        "INSERT INTO targets (target_id, task_id, environment_id, target_path)
         VALUES ($1, $2, $3, '//pkg:lib')",
    )
    .bind(unique("tgt"))
    .bind(&task_id)
    .bind(&environment_id)
    .execute(&pool)
    .await
    .expect("first target path");

    let duplicate = sqlx::query(
        "INSERT INTO targets (target_id, task_id, environment_id, target_path)
         VALUES ($1, $2, $3, '//pkg:lib')",
    )
    .bind(unique("tgt"))
    .bind(&task_id)
    .bind(&environment_id)
    .execute(&pool)
    .await
    .expect_err("duplicate target_path");
    assert_sqlstate(&duplicate, "23505", "targets.task_path unique");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn illegal_id_is_rejected_by_named_check() {
    let pool = migrated_pool().await;
    let err = sqlx::query(
        "INSERT INTO environments (environment_id, created_at) VALUES ($1, $2::timestamptz)",
    )
    .bind("..bad")
    .bind(TS)
    .execute(&pool)
    .await
    .expect_err("illegal environment id");
    assert_sqlstate(&err, "23514", "orion_valid_id CHECK");
}
