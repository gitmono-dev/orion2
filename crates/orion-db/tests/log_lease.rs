use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{TimeDelta, TimeZone, Utc};
use orion_contracts::{ErrorEnvelope, LogManifestObjectKey};
use orion_db::{
    Clock, ExpireLeasesQuery, FinalizeLogCursor, FrozenClock, LEASE_TTL_SECS, OrionDb,
    RandomIdGenerator, RegisterSession, SubmitTask, connect, migrate,
};
use orion_test_support::InfraSession;
use sqlx::PgPool;
use tokio::sync::{Mutex, OnceCell};

static MIGRATED: OnceCell<()> = OnceCell::const_new();
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static TEST_LOCK: Mutex<()> = Mutex::const_new(());

struct Fixture {
    _guard: tokio::sync::MutexGuard<'static, ()>,
    db: OrionDb<FrozenClock, RandomIdGenerator>,
}

struct Claimed {
    environment_id: String,
    worker_id: String,
    attempt_id: String,
    lease_id: String,
}

fn unique(prefix: &str) -> String {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    format!("pt03{prefix}{n:06}{nanos}")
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

fn db(pool: PgPool) -> OrionDb<FrozenClock, RandomIdGenerator> {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let clock = FrozenClock::new(
        Utc.timestamp_opt(1_850_000_000 + (n as i64) * 3_600, 0)
            .single()
            .expect("unique frozen time"),
    );
    OrionDb::new(pool, clock, RandomIdGenerator)
}

async fn store() -> Fixture {
    let guard = TEST_LOCK.lock().await;
    ensure_migrated().await;
    let session = InfraSession::from_env().expect("test infra must be ready");
    Fixture {
        _guard: guard,
        db: db(open_pool(&session).await),
    }
}

async fn drain_expired_leases(db: &OrionDb<FrozenClock, RandomIdGenerator>) {
    let far_future = Utc
        .with_ymd_and_hms(2099, 1, 1, 0, 0, 0)
        .single()
        .expect("drain time");
    loop {
        let result = db
            .expire_leases(far_future, ExpireLeasesQuery { limit: Some(100) })
            .await
            .expect("drain expired leases");
        if result.expired == 0 && !result.has_more {
            break;
        }
    }
}

async fn register(
    db: &OrionDb<FrozenClock, RandomIdGenerator>,
    environment_id: &str,
    worker_id: &str,
) {
    db.register_session(RegisterSession {
        environment_id: environment_id.to_owned(),
        worker_id: worker_id.to_owned(),
        hostname: unique("host"),
        credential_id: unique("cred"),
        request_id: unique("req"),
        actor: unique("actor"),
    })
    .await
    .expect("register");
}

async fn seed_claimed(db: &OrionDb<FrozenClock, RandomIdGenerator>) -> Claimed {
    drain_expired_leases(db).await;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    let submitted = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.clone(),
            idempotency_key: unique("idem"),
            targets: vec!["//app:lib".to_owned()],
            source: None,
            request_id: unique("req"),
            actor: unique("actor"),
        })
        .await
        .expect("submit");
    register(db, &environment_id, &worker_id).await;
    let claim = db
        .claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
        .await
        .expect("claim")
        .expect("work");
    db.init_log_cursor(&environment_id, &claim.attempt_id)
        .await
        .expect("init cursor");
    Claimed {
        environment_id,
        worker_id,
        attempt_id: submitted.attempt_id,
        lease_id: claim.lease_id,
    }
}

fn manifest_key(environment_id: &str, attempt_id: &str) -> String {
    LogManifestObjectKey {
        environment_id: environment_id.to_owned(),
        attempt_id: attempt_id.to_owned(),
    }
    .to_key()
}

fn finalize(
    claimed: &Claimed,
    expected_last_sequence: i64,
    now: chrono::DateTime<Utc>,
) -> FinalizeLogCursor {
    FinalizeLogCursor {
        environment_id: claimed.environment_id.clone(),
        worker_id: claimed.worker_id.clone(),
        lease_id: claimed.lease_id.clone(),
        attempt_id: claimed.attempt_id.clone(),
        manifest_object_key: manifest_key(&claimed.environment_id, &claimed.attempt_id),
        expected_last_sequence,
        now,
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn require_active_lease_accepts_claimed_and_acked() {
    let fx = store().await;
    let db = &fx.db;
    let claimed = seed_claimed(db).await;
    db.require_active_lease(
        &claimed.environment_id,
        &claimed.worker_id,
        &claimed.lease_id,
        &claimed.attempt_id,
        db.clock().now(),
    )
    .await
    .expect("claimed lease");
    db.ack_lease(
        &claimed.environment_id,
        &claimed.worker_id,
        &claimed.lease_id,
        true,
        db.clock().now(),
    )
    .await
    .expect("ack");
    db.require_active_lease(
        &claimed.environment_id,
        &claimed.worker_id,
        &claimed.lease_id,
        &claimed.attempt_id,
        db.clock().now(),
    )
    .await
    .expect("acked lease");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn require_active_lease_rejects_expired_wrong_worker_wrong_attempt_and_l1_after_l2() {
    let fx = store().await;
    let db = &fx.db;
    let claimed = seed_claimed(db).await;

    let wrong_worker = db
        .require_active_lease(
            &claimed.environment_id,
            &unique("worker"),
            &claimed.lease_id,
            &claimed.attempt_id,
            db.clock().now(),
        )
        .await
        .expect_err("wrong worker");
    assert_eq!(wrong_worker.code(), ErrorEnvelope::STALE_LEASE);

    let wrong_attempt = db
        .require_active_lease(
            &claimed.environment_id,
            &claimed.worker_id,
            &claimed.lease_id,
            "pt03att00000000000000000000000001",
            db.clock().now(),
        )
        .await
        .expect_err("wrong attempt");
    assert_eq!(wrong_attempt.code(), ErrorEnvelope::STALE_LEASE);

    db.clock().advance(TimeDelta::seconds(LEASE_TTL_SECS + 1));
    let err = db
        .require_active_lease(
            &claimed.environment_id,
            &claimed.worker_id,
            &claimed.lease_id,
            &claimed.attempt_id,
            db.clock().now(),
        )
        .await
        .expect_err("expired");
    assert_eq!(err.code(), ErrorEnvelope::STALE_LEASE);

    let l1 = seed_claimed(db).await;
    db.clock().advance(TimeDelta::seconds(LEASE_TTL_SECS + 1));
    db.expire_leases(db.clock().now(), ExpireLeasesQuery { limit: Some(10) })
        .await
        .expect("expire");
    let l2 = db
        .claim_next_pending_attempt(&l1.environment_id, &l1.worker_id, db.clock().now())
        .await
        .expect("l2")
        .expect("work");
    assert_ne!(l1.lease_id, l2.lease_id);
    let err = db
        .require_active_lease(
            &l1.environment_id,
            &l1.worker_id,
            &l1.lease_id,
            &l1.attempt_id,
            db.clock().now(),
        )
        .await
        .expect_err("l1 after l2");
    assert_eq!(err.code(), ErrorEnvelope::STALE_LEASE);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn lock_log_cursor_in_txn_returns_the_visible_row() {
    let fx = store().await;
    let db = &fx.db;
    let claimed = seed_claimed(db).await;
    let mut txn = db.begin().await.expect("begin");
    let locked = db
        .lock_log_cursor_in_txn(&mut txn, &claimed.environment_id, &claimed.attempt_id)
        .await
        .expect("lock");
    txn.commit().await.expect("commit");
    assert_eq!(locked.latest_committed_sequence, 0);
    assert_eq!(locked.status, "pending");
    assert!(locked.manifest_object_key.is_none());
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn mark_log_writing_moves_pending_to_writing_and_rejects_complete() {
    let fx = store().await;
    let db = &fx.db;
    let claimed = seed_claimed(db).await;
    let mut txn = db.begin().await.expect("begin");
    db.mark_log_writing_in_txn(&mut txn, &claimed.environment_id, &claimed.attempt_id)
        .await
        .expect("pending to writing");
    db.mark_log_writing_in_txn(&mut txn, &claimed.environment_id, &claimed.attempt_id)
        .await
        .expect("already writing");
    txn.commit().await.expect("commit");
    let cursor = db
        .get_log_cursor(&claimed.environment_id, &claimed.attempt_id)
        .await
        .expect("cursor");
    assert_eq!(cursor.status, "writing");

    db.advance_committed_sequence(&claimed.environment_id, &claimed.attempt_id, 1)
        .await
        .expect("seq 1");
    db.finalize_log_cursor(finalize(&claimed, 1, db.clock().now()))
        .await
        .expect("finalize");
    let mut txn = db.begin().await.expect("begin complete");
    let err = db
        .mark_log_writing_in_txn(&mut txn, &claimed.environment_id, &claimed.attempt_id)
        .await
        .expect_err("complete");
    txn.rollback().await.expect("rollback");
    assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);

    sqlx::query(
        "UPDATE build_log_cursors SET status = 'failed'
         WHERE attempt_id = $1 AND environment_id = $2",
    )
    .bind(&claimed.attempt_id)
    .bind(&claimed.environment_id)
    .execute(db.pool())
    .await
    .expect("mark failed");
    let mut txn = db.begin().await.expect("begin failed");
    let failed = db
        .mark_log_writing_in_txn(&mut txn, &claimed.environment_id, &claimed.attempt_id)
        .await
        .expect_err("failed");
    txn.rollback().await.expect("rollback failed");
    assert_eq!(failed.code(), ErrorEnvelope::INVALID_REQUEST);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn finalize_rejects_empty_expected_mismatch_and_illegal_key() {
    let fx = store().await;
    let db = &fx.db;
    let claimed = seed_claimed(db).await;
    let empty = db
        .finalize_log_cursor(finalize(&claimed, 0, db.clock().now()))
        .await
        .expect_err("empty");
    assert_eq!(empty.code(), ErrorEnvelope::INVALID_REQUEST);

    db.advance_committed_sequence(&claimed.environment_id, &claimed.attempt_id, 1)
        .await
        .expect("seq 1");
    let mismatch = db
        .finalize_log_cursor(finalize(&claimed, 2, db.clock().now()))
        .await
        .expect_err("expected mismatch");
    assert_eq!(mismatch.code(), ErrorEnvelope::CONFLICT);

    let mut illegal = finalize(&claimed, 1, db.clock().now());
    illegal.manifest_object_key = "/environment/env/build/att/log/manifest.json".to_owned();
    let err = db
        .finalize_log_cursor(illegal)
        .await
        .expect_err("illegal key");
    assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn finalize_complete_same_key_and_expected_is_ok() {
    let fx = store().await;
    let db = &fx.db;
    let claimed = seed_claimed(db).await;
    db.advance_committed_sequence(&claimed.environment_id, &claimed.attempt_id, 1)
        .await
        .expect("seq 1");
    db.finalize_log_cursor(finalize(&claimed, 1, db.clock().now()))
        .await
        .expect("first finalize");
    db.finalize_log_cursor(finalize(&claimed, 1, db.clock().now()))
        .await
        .expect("replay");
    let mismatch = db
        .finalize_log_cursor(finalize(&claimed, 2, db.clock().now()))
        .await
        .expect_err("complete expected mismatch");
    assert_eq!(mismatch.code(), ErrorEnvelope::CONFLICT);
    let cursor = db
        .get_log_cursor(&claimed.environment_id, &claimed.attempt_id)
        .await
        .expect("cursor");
    assert_eq!(cursor.status, "complete");
    assert_eq!(
        cursor.manifest_object_key.as_deref(),
        Some(manifest_key(&claimed.environment_id, &claimed.attempt_id).as_str())
    );
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn get_log_cursor_is_environment_isolated() {
    let fx = store().await;
    let db = &fx.db;
    let claimed = seed_claimed(db).await;
    let err = db
        .get_log_cursor(&unique("env"), &claimed.attempt_id)
        .await
        .expect_err("cross env");
    assert_eq!(err.code(), ErrorEnvelope::NOT_FOUND);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn finalize_in_txn_rollback_does_not_write() {
    let fx = store().await;
    let db = &fx.db;
    let claimed = seed_claimed(db).await;
    db.advance_committed_sequence(&claimed.environment_id, &claimed.attempt_id, 1)
        .await
        .expect("seq 1");
    let mut txn = db.begin().await.expect("begin");
    db.finalize_log_cursor_in_txn(&mut txn, finalize(&claimed, 1, db.clock().now()))
        .await
        .expect("in txn");
    txn.rollback().await.expect("rollback");
    let cursor = db
        .get_log_cursor(&claimed.environment_id, &claimed.attempt_id)
        .await
        .expect("cursor");
    assert_eq!(cursor.status, "pending");
    assert!(cursor.manifest_object_key.is_none());
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn schema_has_no_log_body_columns() {
    let fx = store().await;
    let db = &fx.db;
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
