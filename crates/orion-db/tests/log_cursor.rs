use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{TimeZone, Utc};
use orion_contracts::ErrorEnvelope;
use orion_db::{FrozenClock, OrionDb, RandomIdGenerator, SubmitTask, connect, migrate};
use orion_test_support::InfraSession;
use sqlx::{PgPool, Row};
use tokio::sync::OnceCell;

static MIGRATED: OnceCell<()> = OnceCell::const_new();
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn unique(prefix: &str) -> String {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    format!("pt07{prefix}{n:06}{nanos}")
}

async fn ensure_migrated() {
    MIGRATED
        .get_or_init(|| async {
            let session = InfraSession::from_env().expect("test infra must be ready");
            let pool = open_pool(&session).await;
            migrate(&pool).await.expect("apply schema v1");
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

fn make_db(pool: PgPool) -> OrionDb<FrozenClock, RandomIdGenerator> {
    let clock = FrozenClock::new(
        Utc.with_ymd_and_hms(2026, 9, 13, 16, 0, 0)
            .single()
            .expect("fixed time"),
    );
    OrionDb::new(pool, clock, RandomIdGenerator)
}

async fn store() -> OrionDb<FrozenClock, RandomIdGenerator> {
    ensure_migrated().await;
    let session = InfraSession::from_env().expect("test infra must be ready");
    make_db(open_pool(&session).await)
}

fn submit(environment_id: &str) -> SubmitTask {
    SubmitTask {
        operation: Default::default(),
        environment_id: environment_id.to_owned(),
        idempotency_key: unique("idem"),
        targets: vec!["//app:lib".to_owned()],
        source: None,
        request_id: unique("req"),
        actor: unique("actor"),
    }
}

struct CursorRow {
    latest_committed_sequence: i64,
    manifest_object_key: Option<String>,
    status: String,
}

async fn load_cursor(
    db: &OrionDb<FrozenClock, RandomIdGenerator>,
    attempt_id: &str,
) -> Option<CursorRow> {
    let row = sqlx::query(
        "SELECT latest_committed_sequence, manifest_object_key, status
         FROM build_log_cursors WHERE attempt_id = $1",
    )
    .bind(attempt_id)
    .fetch_optional(db.pool())
    .await
    .expect("load cursor")?;
    Some(CursorRow {
        latest_committed_sequence: row.try_get("latest_committed_sequence").expect("sequence"),
        manifest_object_key: row.try_get("manifest_object_key").expect("manifest"),
        status: row.try_get("status").expect("status"),
    })
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn init_log_cursor_starts_pending_at_zero() {
    let db = store().await;
    let environment_id = unique("env");
    let submitted = db
        .submit_task(submit(&environment_id))
        .await
        .expect("submit");
    db.init_log_cursor(&environment_id, &submitted.attempt_id)
        .await
        .expect("init");
    let cursor = load_cursor(&db, &submitted.attempt_id).await.expect("row");
    assert_eq!(cursor.latest_committed_sequence, 0);
    assert_eq!(cursor.status, "pending");
    assert!(cursor.manifest_object_key.is_none());
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn advance_is_monotonic_plus_one() {
    let db = store().await;
    let environment_id = unique("env");
    let submitted = db
        .submit_task(submit(&environment_id))
        .await
        .expect("submit");
    db.init_log_cursor(&environment_id, &submitted.attempt_id)
        .await
        .expect("init");
    db.advance_committed_sequence(&environment_id, &submitted.attempt_id, 1)
        .await
        .expect("first");
    db.advance_committed_sequence(&environment_id, &submitted.attempt_id, 2)
        .await
        .expect("second");
    let cursor = load_cursor(&db, &submitted.attempt_id).await.expect("row");
    assert_eq!(cursor.latest_committed_sequence, 2);
    assert_eq!(cursor.status, "pending");
    assert!(cursor.manifest_object_key.is_none());
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn gap_and_backtrack_are_rejected() {
    let db = store().await;
    let environment_id = unique("env");
    let submitted = db
        .submit_task(submit(&environment_id))
        .await
        .expect("submit");
    db.init_log_cursor(&environment_id, &submitted.attempt_id)
        .await
        .expect("init");
    let gap = db
        .advance_committed_sequence(&environment_id, &submitted.attempt_id, 2)
        .await
        .expect_err("gap");
    assert_eq!(gap.code(), ErrorEnvelope::INVALID_REQUEST);
    let back = db
        .advance_committed_sequence(&environment_id, &submitted.attempt_id, 0)
        .await
        .expect_err("backtrack");
    assert_eq!(back.code(), ErrorEnvelope::INVALID_REQUEST);
    db.advance_committed_sequence(&environment_id, &submitted.attempt_id, 1)
        .await
        .expect("first");
    let stay = db
        .advance_committed_sequence(&environment_id, &submitted.attempt_id, 1)
        .await
        .expect_err("stay");
    assert_eq!(stay.code(), ErrorEnvelope::INVALID_REQUEST);
    let cursor = load_cursor(&db, &submitted.attempt_id).await.expect("row");
    assert_eq!(cursor.latest_committed_sequence, 1);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn schema_has_no_log_body_columns() {
    let db = store().await;
    let log_columns: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns
         WHERE table_schema = 'public'
           AND column_name IN ('log_output', 'log_output_file', 'chunk', 'body')",
    )
    .fetch_one(db.pool())
    .await
    .expect("columns");
    assert_eq!(log_columns, 0);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn init_and_advance_are_environment_isolated() {
    let db = store().await;
    let environment_id = unique("env");
    let submitted = db
        .submit_task(submit(&environment_id))
        .await
        .expect("submit");
    let other = unique("env");
    let err = db
        .init_log_cursor(&other, &submitted.attempt_id)
        .await
        .expect_err("cross env init");
    assert_eq!(err.code(), ErrorEnvelope::NOT_FOUND);
    db.init_log_cursor(&environment_id, &submitted.attempt_id)
        .await
        .expect("init");
    let err = db
        .advance_committed_sequence(&other, &submitted.attempt_id, 1)
        .await
        .expect_err("cross env advance");
    assert_eq!(err.code(), ErrorEnvelope::NOT_FOUND);
    let cursor = load_cursor(&db, &submitted.attempt_id).await.expect("row");
    assert_eq!(cursor.latest_committed_sequence, 0);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn duplicate_init_conflicts() {
    let db = store().await;
    let environment_id = unique("env");
    let submitted = db
        .submit_task(submit(&environment_id))
        .await
        .expect("submit");
    db.init_log_cursor(&environment_id, &submitted.attempt_id)
        .await
        .expect("init");
    let err = db
        .init_log_cursor(&environment_id, &submitted.attempt_id)
        .await
        .expect_err("duplicate");
    assert_eq!(err.code(), ErrorEnvelope::CONFLICT);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn init_log_cursor_in_txn_rollback_leaves_no_row() {
    let db = store().await;
    let environment_id = unique("env");
    let submitted = db
        .submit_task(submit(&environment_id))
        .await
        .expect("submit");
    let mut txn = db.begin().await.expect("begin");
    db.init_log_cursor_in_txn(&mut txn, &environment_id, &submitted.attempt_id)
        .await
        .expect("in txn");
    txn.rollback().await.expect("rollback");
    assert!(load_cursor(&db, &submitted.attempt_id).await.is_none());
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn init_log_cursor_is_visible_on_a_new_pool() {
    let first = store().await;
    let environment_id = unique("env");
    let submitted = first
        .submit_task(submit(&environment_id))
        .await
        .expect("submit");
    first
        .init_log_cursor(&environment_id, &submitted.attempt_id)
        .await
        .expect("init");
    let session = InfraSession::from_env().expect("test infra must be ready");
    let other = make_db(open_pool(&session).await);
    let cursor = load_cursor(&other, &submitted.attempt_id)
        .await
        .expect("reconnect");
    assert_eq!(cursor.latest_committed_sequence, 0);
    assert_eq!(cursor.status, "pending");
    assert!(cursor.manifest_object_key.is_none());
}
