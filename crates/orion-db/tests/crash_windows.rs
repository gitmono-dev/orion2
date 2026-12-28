use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{TimeDelta, TimeZone, Utc};
use orion_contracts::ErrorEnvelope;
use orion_db::{
    Clock, CompleteAttempt, ExpireLeasesQuery, FrozenClock, LEASE_TTL_SECS, OrionDb,
    RandomIdGenerator, RegisterSession, RetryTask, SubmitTask, connect, migrate,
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

fn unique(prefix: &str) -> String {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    format!("pt08{prefix}{n:06}{nanos}")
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
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let clock = FrozenClock::new(
        Utc.timestamp_opt(1_900_000_000 + (n as i64) * 3_600, 0)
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
        db: make_db(open_pool(&session).await),
    }
}

async fn submitted_task(
    db: &OrionDb<FrozenClock, RandomIdGenerator>,
    environment_id: &str,
) -> orion_db::SubmitTaskResult {
    db.submit_task(SubmitTask {
        operation: Default::default(),
        environment_id: environment_id.to_owned(),
        idempotency_key: unique("idem"),
        targets: vec!["//app:lib".to_owned()],
        source: None,
        request_id: unique("req"),
        actor: unique("actor"),
    })
    .await
    .expect("submit")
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
) -> String {
    db.register_session(RegisterSession {
        environment_id: environment_id.to_owned(),
        worker_id: worker_id.to_owned(),
        hostname: unique("host"),
        credential_id: unique("cred"),
        request_id: unique("req"),
        actor: unique("actor"),
    })
    .await
    .expect("register")
}

fn complete(
    environment_id: &str,
    worker_id: &str,
    lease_id: &str,
    success: bool,
    now: chrono::DateTime<Utc>,
) -> CompleteAttempt {
    CompleteAttempt {
        environment_id: environment_id.to_owned(),
        worker_id: worker_id.to_owned(),
        lease_id: lease_id.to_owned(),
        success,
        exit_code: if success { Some(0) } else { Some(1) },
        request_id: unique("req"),
        actor: unique("actor"),
        now,
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn rollback_submit_leaves_no_new_rows() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let mut txn = db.begin().await.expect("begin");
    let submitted = db
        .submit_task_in_txn(
            &mut txn,
            SubmitTask {
                operation: Default::default(),
                environment_id: environment_id.clone(),
                idempotency_key: unique("idem"),
                targets: vec!["//app:lib".to_owned()],
                source: None,
                request_id: unique("req"),
                actor: unique("actor"),
            },
        )
        .await
        .expect("in txn");
    txn.rollback().await.expect("rollback");
    let err = db
        .get_task(&environment_id, &submitted.task_id)
        .await
        .expect_err("rolled back");
    assert_eq!(err.code(), ErrorEnvelope::NOT_FOUND);
    let env_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM environments WHERE environment_id = $1")
            .bind(&environment_id)
            .fetch_one(db.pool())
            .await
            .expect("env");
    assert_eq!(env_count, 0);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn commit_is_visible_after_reconnect() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let submitted = submitted_task(db, &environment_id).await;
    let session = InfraSession::from_env().expect("test infra must be ready");
    let other = make_db(open_pool(&session).await);
    let task = other
        .get_task(&environment_id, &submitted.task_id)
        .await
        .expect("reconnect");
    assert_eq!(task.task_id, submitted.task_id);
    assert_eq!(task.status, "accepted");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks WHERE task_id = $1")
        .bind(&submitted.task_id)
        .fetch_one(other.pool())
        .await
        .expect("count");
    assert_eq!(count, 1);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn concurrent_claim_only_one_succeeds() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_a = unique("worker");
    let worker_b = unique("worker");
    submitted_task(db, &environment_id).await;
    register(db, &environment_id, &worker_a).await;
    register(db, &environment_id, &worker_b).await;
    let now = db.clock().now();
    let (a, b) = tokio::join!(
        db.claim_next_pending_attempt(&environment_id, &worker_a, now),
        db.claim_next_pending_attempt(&environment_id, &worker_b, now),
    );
    let a = a.expect("a");
    let b = b.expect("b");
    assert_eq!(usize::from(a.is_some()) + usize::from(b.is_some()), 1);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn stale_complete_is_rejected() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    let submitted = submitted_task(db, &environment_id).await;
    register(db, &environment_id, &worker_id).await;
    let claimed = db
        .claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
        .await
        .expect("claim")
        .expect("work");
    let err = db
        .complete_attempt(complete(
            &environment_id,
            &unique("other"),
            &claimed.lease_id,
            true,
            db.clock().now(),
        ))
        .await
        .expect_err("wrong worker");
    assert_eq!(err.code(), ErrorEnvelope::STALE_LEASE);
    let status: String = sqlx::query_scalar("SELECT status FROM tasks WHERE task_id = $1")
        .bind(&submitted.task_id)
        .fetch_one(db.pool())
        .await
        .expect("task");
    assert_eq!(status, "running");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn retry_then_old_lease_complete_is_stale() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    let submitted = submitted_task(db, &environment_id).await;
    register(db, &environment_id, &worker_id).await;
    let claimed = db
        .claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
        .await
        .expect("claim")
        .expect("work");
    db.complete_attempt(complete(
        &environment_id,
        &worker_id,
        &claimed.lease_id,
        false,
        db.clock().now(),
    ))
    .await
    .expect("fail");
    let retried = db
        .retry_task(RetryTask {
            environment_id: environment_id.clone(),
            task_id: submitted.task_id.clone(),
            idempotency_key: None,
            request_id: unique("req"),
            actor: unique("actor"),
        })
        .await
        .expect("retry");
    assert_ne!(retried.attempt_id, submitted.attempt_id);
    let err = db
        .complete_attempt(complete(
            &environment_id,
            &worker_id,
            &claimed.lease_id,
            true,
            db.clock().now(),
        ))
        .await
        .expect_err("old lease");
    assert_eq!(err.code(), ErrorEnvelope::STALE_LEASE);
    let new_status: String =
        sqlx::query_scalar("SELECT status FROM build_attempts WHERE attempt_id = $1")
            .bind(&retried.attempt_id)
            .fetch_one(db.pool())
            .await
            .expect("new attempt");
    assert_eq!(new_status, "pending");
    let old_status: String =
        sqlx::query_scalar("SELECT status FROM build_attempts WHERE attempt_id = $1")
            .bind(&submitted.attempt_id)
            .fetch_one(db.pool())
            .await
            .expect("old attempt");
    assert_eq!(old_status, "failed");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn expire_then_another_worker_reclaims() {
    let fx = store().await;
    let db = &fx.db;
    drain_expired_leases(db).await;
    let environment_id = unique("env");
    let worker_a = unique("worker");
    let submitted = submitted_task(db, &environment_id).await;
    register(db, &environment_id, &worker_a).await;
    let l1 = db
        .claim_next_pending_attempt(&environment_id, &worker_a, db.clock().now())
        .await
        .expect("claim")
        .expect("work");
    db.clock().advance(TimeDelta::seconds(LEASE_TTL_SECS + 1));
    db.expire_leases(db.clock().now(), ExpireLeasesQuery { limit: Some(10) })
        .await
        .expect("expire");
    let worker_b = unique("worker");
    register(db, &environment_id, &worker_b).await;
    let l2 = db
        .claim_next_pending_attempt(&environment_id, &worker_b, db.clock().now())
        .await
        .expect("reclaim")
        .expect("work");
    assert_eq!(l2.attempt_id, submitted.attempt_id);
    assert_ne!(l1.lease_id, l2.lease_id);
    let err = db
        .complete_attempt(complete(
            &environment_id,
            &worker_a,
            &l1.lease_id,
            true,
            db.clock().now(),
        ))
        .await
        .expect_err("stale after expire");
    assert_eq!(err.code(), ErrorEnvelope::STALE_LEASE);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks WHERE task_id = $1")
        .bind(&submitted.task_id)
        .fetch_one(db.pool())
        .await
        .expect("task still present");
    assert_eq!(count, 1);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn same_worker_l1_complete_after_l2_is_stale() {
    let fx = store().await;
    let db = &fx.db;
    drain_expired_leases(db).await;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    let submitted = submitted_task(db, &environment_id).await;
    register(db, &environment_id, &worker_id).await;
    let l1 = db
        .claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
        .await
        .expect("l1")
        .expect("work");
    db.clock().advance(TimeDelta::seconds(LEASE_TTL_SECS + 1));
    db.expire_leases(db.clock().now(), ExpireLeasesQuery { limit: Some(10) })
        .await
        .expect("expire");
    let l2 = db
        .claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
        .await
        .expect("l2")
        .expect("work");
    assert_ne!(l1.lease_id, l2.lease_id);
    let err = db
        .complete_attempt(complete(
            &environment_id,
            &worker_id,
            &l1.lease_id,
            true,
            db.clock().now(),
        ))
        .await
        .expect_err("stale l1");
    assert_eq!(err.code(), ErrorEnvelope::STALE_LEASE);
    let current: String =
        sqlx::query_scalar("SELECT lease_id FROM build_attempts WHERE attempt_id = $1")
            .bind(&submitted.attempt_id)
            .fetch_one(db.pool())
            .await
            .expect("lease");
    assert_eq!(current, l2.lease_id);
    let status: String =
        sqlx::query_scalar("SELECT status FROM dispatch_leases WHERE lease_id = $1")
            .bind(&l2.lease_id)
            .fetch_one(db.pool())
            .await
            .expect("l2");
    assert_eq!(status, "claimed");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn expire_in_txn_rollback_leaves_leases() {
    let fx = store().await;
    let db = &fx.db;
    drain_expired_leases(db).await;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    submitted_task(db, &environment_id).await;
    register(db, &environment_id, &worker_id).await;
    let claimed = db
        .claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
        .await
        .expect("claim")
        .expect("work");
    db.clock().advance(TimeDelta::seconds(LEASE_TTL_SECS + 1));
    let mut txn = db.begin().await.expect("begin");
    db.expire_leases_in_txn(
        &mut txn,
        db.clock().now(),
        ExpireLeasesQuery { limit: Some(10) },
    )
    .await
    .expect("expire");
    txn.rollback().await.expect("rollback");
    let status: String =
        sqlx::query_scalar("SELECT status FROM dispatch_leases WHERE lease_id = $1")
            .bind(&claimed.lease_id)
            .fetch_one(db.pool())
            .await
            .expect("lease");
    assert_eq!(status, "claimed");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn expire_limit_leaves_residual_has_more() {
    let fx = store().await;
    let db = &fx.db;
    drain_expired_leases(db).await;
    let environment_id = unique("env");
    for _ in 0..3 {
        let worker_id = unique("worker");
        submitted_task(db, &environment_id).await;
        register(db, &environment_id, &worker_id).await;
        db.claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
            .await
            .expect("claim")
            .expect("work");
    }
    db.clock().advance(TimeDelta::seconds(LEASE_TTL_SECS + 1));
    let first = db
        .expire_leases(db.clock().now(), ExpireLeasesQuery { limit: Some(2) })
        .await
        .expect("expire 1");
    assert_eq!(first.expired, 2);
    assert!(first.has_more);
    let residual: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM dispatch_leases
         WHERE environment_id = $1 AND status IN ('claimed', 'acked')",
    )
    .bind(&environment_id)
    .fetch_one(db.pool())
    .await
    .expect("residual");
    assert_eq!(residual, 1);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn connect_url_host_is_not_mega() {
    let _fx = store().await;
    let session = InfraSession::from_env().expect("test infra must be ready");
    let host = session.postgres_host();
    assert_eq!(host, "127.0.0.1");
    assert!(!host.to_ascii_lowercase().contains("mega"));
    let url = session
        .postgres_connect_url()
        .expect("postgres connect url");
    let redacted = format!("{url}");
    assert!(!redacted.to_ascii_lowercase().contains("mega"));
    assert!(redacted.contains("127.0.0.1"));
}

async fn reconnect() -> OrionDb<FrozenClock, RandomIdGenerator> {
    let session = InfraSession::from_env().expect("test infra must be ready");
    make_db(open_pool(&session).await)
}

async fn attempt_status(db: &OrionDb<FrozenClock, RandomIdGenerator>, attempt_id: &str) -> String {
    sqlx::query_scalar("SELECT status FROM build_attempts WHERE attempt_id = $1")
        .bind(attempt_id)
        .fetch_one(db.pool())
        .await
        .expect("attempt status")
}

async fn lease_status(db: &OrionDb<FrozenClock, RandomIdGenerator>, lease_id: &str) -> String {
    sqlx::query_scalar("SELECT status FROM dispatch_leases WHERE lease_id = $1")
        .bind(lease_id)
        .fetch_one(db.pool())
        .await
        .expect("lease status")
}

async fn attempt_count(db: &OrionDb<FrozenClock, RandomIdGenerator>, task_id: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM build_attempts WHERE task_id = $1")
        .bind(task_id)
        .fetch_one(db.pool())
        .await
        .expect("attempt count")
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn retry_in_txn_rollback_and_commit_reconnect() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    let submitted = submitted_task(db, &environment_id).await;
    register(db, &environment_id, &worker_id).await;
    let claimed = db
        .claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
        .await
        .expect("claim")
        .expect("work");
    db.complete_attempt(complete(
        &environment_id,
        &worker_id,
        &claimed.lease_id,
        false,
        db.clock().now(),
    ))
    .await
    .expect("fail");
    let mut txn = db.begin().await.expect("begin");
    let retried = db
        .retry_task_in_txn(
            &mut txn,
            RetryTask {
                environment_id: environment_id.clone(),
                task_id: submitted.task_id.clone(),
                idempotency_key: None,
                request_id: unique("req"),
                actor: unique("actor"),
            },
        )
        .await
        .expect("retry in txn");
    txn.rollback().await.expect("rollback");
    assert_eq!(attempt_count(db, &submitted.task_id).await, 1);
    assert_eq!(
        db.get_task(&environment_id, &submitted.task_id)
            .await
            .expect("task")
            .status,
        "failed"
    );
    db.retry_task(RetryTask {
        environment_id: environment_id.clone(),
        task_id: submitted.task_id.clone(),
        idempotency_key: None,
        request_id: unique("req"),
        actor: unique("actor"),
    })
    .await
    .expect("retry commit");
    let other = reconnect().await;
    let task = other
        .get_task(&environment_id, &submitted.task_id)
        .await
        .expect("reconnect");
    assert_eq!(task.status, "accepted");
    assert_eq!(attempt_count(&other, &submitted.task_id).await, 2);
    let _ = retried;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn claim_in_txn_rollback_and_commit_reconnect() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    let submitted = submitted_task(db, &environment_id).await;
    register(db, &environment_id, &worker_id).await;
    let mut txn = db.begin().await.expect("begin");
    let claimed = db
        .claim_in_txn(&mut txn, &environment_id, &worker_id, db.clock().now())
        .await
        .expect("claim in txn")
        .expect("work");
    txn.rollback().await.expect("rollback");
    assert_eq!(attempt_status(db, &submitted.attempt_id).await, "pending");
    let lease_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM dispatch_leases WHERE lease_id = $1")
            .bind(&claimed.lease_id)
            .fetch_one(db.pool())
            .await
            .expect("lease");
    assert_eq!(lease_count, 0);
    let committed = db
        .claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
        .await
        .expect("claim commit")
        .expect("work");
    let other = reconnect().await;
    assert_eq!(
        attempt_status(&other, &submitted.attempt_id).await,
        "leased"
    );
    assert_eq!(lease_status(&other, &committed.lease_id).await, "claimed");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn ack_true_in_txn_rollback_and_commit_reconnect() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    let submitted = submitted_task(db, &environment_id).await;
    register(db, &environment_id, &worker_id).await;
    let claimed = db
        .claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
        .await
        .expect("claim")
        .expect("work");
    let mut txn = db.begin().await.expect("begin");
    db.ack_lease_in_txn(
        &mut txn,
        &environment_id,
        &worker_id,
        &claimed.lease_id,
        true,
        db.clock().now(),
    )
    .await
    .expect("ack in txn");
    txn.rollback().await.expect("rollback");
    assert_eq!(lease_status(db, &claimed.lease_id).await, "claimed");
    assert_eq!(attempt_status(db, &submitted.attempt_id).await, "leased");
    db.ack_lease(
        &environment_id,
        &worker_id,
        &claimed.lease_id,
        true,
        db.clock().now(),
    )
    .await
    .expect("ack commit");
    let other = reconnect().await;
    assert_eq!(lease_status(&other, &claimed.lease_id).await, "acked");
    assert_eq!(
        attempt_status(&other, &submitted.attempt_id).await,
        "running"
    );
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn ack_false_in_txn_rollback_and_commit_reconnect() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    let submitted = submitted_task(db, &environment_id).await;
    register(db, &environment_id, &worker_id).await;
    let claimed = db
        .claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
        .await
        .expect("claim")
        .expect("work");
    let mut txn = db.begin().await.expect("begin");
    db.ack_lease_in_txn(
        &mut txn,
        &environment_id,
        &worker_id,
        &claimed.lease_id,
        false,
        db.clock().now(),
    )
    .await
    .expect("nack in txn");
    txn.rollback().await.expect("rollback");
    assert_eq!(lease_status(db, &claimed.lease_id).await, "claimed");
    assert_eq!(attempt_status(db, &submitted.attempt_id).await, "leased");
    db.ack_lease(
        &environment_id,
        &worker_id,
        &claimed.lease_id,
        false,
        db.clock().now(),
    )
    .await
    .expect("nack commit");
    let other = reconnect().await;
    assert_eq!(lease_status(&other, &claimed.lease_id).await, "released");
    assert_eq!(
        attempt_status(&other, &submitted.attempt_id).await,
        "pending"
    );
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn complete_in_txn_rollback_and_commit_reconnect() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    let submitted = submitted_task(db, &environment_id).await;
    register(db, &environment_id, &worker_id).await;
    let claimed = db
        .claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
        .await
        .expect("claim")
        .expect("work");
    let mut txn = db.begin().await.expect("begin");
    db.complete_in_txn(
        &mut txn,
        complete(
            &environment_id,
            &worker_id,
            &claimed.lease_id,
            true,
            db.clock().now(),
        ),
    )
    .await
    .expect("complete in txn");
    txn.rollback().await.expect("rollback");
    assert_eq!(lease_status(db, &claimed.lease_id).await, "claimed");
    assert_eq!(attempt_status(db, &submitted.attempt_id).await, "leased");
    db.complete_attempt(complete(
        &environment_id,
        &worker_id,
        &claimed.lease_id,
        true,
        db.clock().now(),
    ))
    .await
    .expect("complete commit");
    let other = reconnect().await;
    assert_eq!(lease_status(&other, &claimed.lease_id).await, "released");
    assert_eq!(
        attempt_status(&other, &submitted.attempt_id).await,
        "succeeded"
    );
    let task = other
        .get_task(&environment_id, &submitted.task_id)
        .await
        .expect("task");
    assert_eq!(task.status, "succeeded");
}
