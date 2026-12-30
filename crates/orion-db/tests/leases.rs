use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use orion_contracts::ErrorEnvelope;
use orion_db::{
    Clock, CompleteAttempt, ExpireLeasesQuery, FrozenClock, LEASE_TTL_SECS, OrionDb,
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

fn unique(prefix: &str) -> String {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    format!("pt04{prefix}{n:06}{nanos}")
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
        Utc.timestamp_opt(1_800_000_000 + (n as i64) * 3_600, 0)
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

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn claim_without_session_conflicts() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    submitted_task(db, &environment_id).await;
    let err = db
        .claim_next_pending_attempt(&environment_id, "pt04worker01", db.clock().now())
        .await
        .expect_err("no session");
    assert_eq!(err.code(), ErrorEnvelope::CONFLICT);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn jwt_credential_is_rejected() {
    let fx = store().await;
    let db = &fx.db;
    let err = db
        .register_session(RegisterSession {
            environment_id: unique("env"),
            worker_id: unique("worker"),
            hostname: unique("host"),
            credential_id: "eyJhbGciOiJub25lIn0".to_owned(),
            request_id: unique("req"),
            actor: unique("actor"),
        })
        .await
        .expect_err("jwt");
    assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn duplicate_connected_session_conflicts() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    register(db, &environment_id, &worker_id).await;
    let err = db
        .register_session(RegisterSession {
            environment_id,
            worker_id,
            hostname: unique("host"),
            credential_id: unique("cred"),
            request_id: unique("req"),
            actor: unique("actor"),
        })
        .await
        .expect_err("duplicate");
    assert_eq!(err.code(), ErrorEnvelope::CONFLICT);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn concurrent_register_same_worker_conflicts() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    db.ensure_environment(&environment_id)
        .await
        .expect("environment");
    let worker_id = unique("worker");
    let (first, second) = tokio::join!(
        db.register_session(RegisterSession {
            environment_id: environment_id.clone(),
            worker_id: worker_id.clone(),
            hostname: unique("host"),
            credential_id: unique("cred"),
            request_id: unique("req"),
            actor: unique("actor"),
        }),
        db.register_session(RegisterSession {
            environment_id,
            worker_id,
            hostname: unique("host"),
            credential_id: unique("cred"),
            request_id: unique("req"),
            actor: unique("actor"),
        }),
    );
    let outcomes = [first, second];
    let successes = outcomes.iter().filter(|result| result.is_ok()).count();
    let conflicts = outcomes
        .iter()
        .filter(|result| {
            result
                .as_ref()
                .err()
                .is_some_and(|err| err.code() == ErrorEnvelope::CONFLICT)
        })
        .count();
    assert_eq!(successes, 1);
    assert_eq!(conflicts, 1);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn claim_sets_running_and_lease_ttl() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    let submitted = submitted_task(db, &environment_id).await;
    register(db, &environment_id, &worker_id).await;
    let now = db.clock().now();
    let claimed = db
        .claim_next_pending_attempt(&environment_id, &worker_id, now)
        .await
        .expect("claim")
        .expect("work");
    assert_eq!(claimed.attempt_id, submitted.attempt_id);
    let task = db
        .get_task(&environment_id, &submitted.task_id)
        .await
        .expect("task");
    assert_eq!(task.status, "running");
    let expires_at: DateTime<Utc> =
        sqlx::query_scalar("SELECT expires_at FROM dispatch_leases WHERE lease_id = $1")
            .bind(&claimed.lease_id)
            .fetch_one(db.pool())
            .await
            .expect("expires");
    assert_eq!(expires_at, now + TimeDelta::seconds(LEASE_TTL_SECS));
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn get_active_lease_returns_claimed_and_acked_records() {
    let fx = store().await;
    let db = &fx.db;
    let claimed_env = unique("env");
    let claimed_worker = unique("worker");
    submitted_task(db, &claimed_env).await;
    register(db, &claimed_env, &claimed_worker).await;
    let claimed = db
        .claim_next_pending_attempt(&claimed_env, &claimed_worker, db.clock().now())
        .await
        .expect("claim")
        .expect("work");
    let active = db
        .get_active_lease(&claimed_env, &claimed_worker, db.clock().now())
        .await
        .expect("claimed active lease");
    assert_eq!(active.lease_id, claimed.lease_id);
    assert_eq!(active.attempt_id, claimed.attempt_id);
    assert_eq!(active.status, "claimed");
    assert_eq!(active.generation, 1);
    assert_eq!(active.acked_at, None);

    let acked_env = unique("env");
    let acked_worker = unique("worker");
    submitted_task(db, &acked_env).await;
    register(db, &acked_env, &acked_worker).await;
    let acked = db
        .claim_next_pending_attempt(&acked_env, &acked_worker, db.clock().now())
        .await
        .expect("claim for ack")
        .expect("work");
    db.ack_lease(
        &acked_env,
        &acked_worker,
        &acked.lease_id,
        true,
        db.clock().now(),
    )
    .await
    .expect("ack");
    let active = db
        .get_active_lease(&acked_env, &acked_worker, db.clock().now())
        .await
        .expect("acked active lease");
    assert_eq!(active.lease_id, acked.lease_id);
    assert_eq!(active.status, "acked");
    assert!(active.acked_at.is_some());
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn get_active_lease_returns_not_found_without_claimed_or_acked() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    register(db, &environment_id, &worker_id).await;
    let err = db
        .get_active_lease(&environment_id, &worker_id, db.clock().now())
        .await
        .expect_err("no lease");
    assert_eq!(err.code(), ErrorEnvelope::NOT_FOUND);

    let submitted = submitted_task(db, &environment_id).await;
    let claimed = db
        .claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
        .await
        .expect("claim")
        .expect("work");
    db.ack_lease(
        &environment_id,
        &worker_id,
        &claimed.lease_id,
        false,
        db.clock().now(),
    )
    .await
    .expect("nack");
    let err = db
        .get_active_lease(&environment_id, &worker_id, db.clock().now())
        .await
        .expect_err("released lease");
    assert_eq!(err.code(), ErrorEnvelope::NOT_FOUND);
    let attempt: String =
        sqlx::query_scalar("SELECT status FROM build_attempts WHERE attempt_id = $1")
            .bind(submitted.attempt_id)
            .fetch_one(db.pool())
            .await
            .expect("attempt");
    assert_eq!(attempt, "pending");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn get_active_lease_rejects_expired_claimed_and_acked() {
    let fx = store().await;
    let db = &fx.db;
    for ack in [false, true] {
        let environment_id = unique("env");
        let worker_id = unique("worker");
        submitted_task(db, &environment_id).await;
        register(db, &environment_id, &worker_id).await;
        let claimed = db
            .claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
            .await
            .expect("claim")
            .expect("work");
        if ack {
            db.ack_lease(
                &environment_id,
                &worker_id,
                &claimed.lease_id,
                true,
                db.clock().now(),
            )
            .await
            .expect("ack");
        }
        sqlx::query("UPDATE dispatch_leases SET expires_at = $2 WHERE lease_id = $1")
            .bind(&claimed.lease_id)
            .bind(db.clock().now())
            .execute(db.pool())
            .await
            .expect("expire at now");
        let err = db
            .get_active_lease(&environment_id, &worker_id, db.clock().now())
            .await
            .expect_err("expired active lease");
        assert_eq!(err.code(), ErrorEnvelope::NOT_FOUND);
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn heartbeat_extends_expires_at() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    submitted_task(db, &environment_id).await;
    register(db, &environment_id, &worker_id).await;
    let claimed = db
        .claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
        .await
        .expect("claim")
        .expect("work");
    db.clock().advance(TimeDelta::seconds(10));
    let later = db.clock().now();
    db.heartbeat(&environment_id, &worker_id, later)
        .await
        .expect("heartbeat");
    let expires_at: DateTime<Utc> =
        sqlx::query_scalar("SELECT expires_at FROM dispatch_leases WHERE lease_id = $1")
            .bind(&claimed.lease_id)
            .fetch_one(db.pool())
            .await
            .expect("expires");
    assert_eq!(expires_at, later + TimeDelta::seconds(LEASE_TTL_SECS));
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn heartbeat_does_not_extend_expired_claimed_or_acked() {
    let fx = store().await;
    let db = &fx.db;
    for ack in [false, true] {
        let environment_id = unique("env");
        let worker_id = unique("worker");
        submitted_task(db, &environment_id).await;
        register(db, &environment_id, &worker_id).await;
        let claimed = db
            .claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
            .await
            .expect("claim")
            .expect("work");
        if ack {
            db.ack_lease(
                &environment_id,
                &worker_id,
                &claimed.lease_id,
                true,
                db.clock().now(),
            )
            .await
            .expect("ack");
        }
        let expired_at = db.clock().now();
        sqlx::query("UPDATE dispatch_leases SET expires_at = $2 WHERE lease_id = $1")
            .bind(&claimed.lease_id)
            .bind(expired_at)
            .execute(db.pool())
            .await
            .expect("expire at now");
        db.clock().advance(TimeDelta::seconds(10));
        db.heartbeat(&environment_id, &worker_id, db.clock().now())
            .await
            .expect("heartbeat with expired lease");
        let actual: DateTime<Utc> =
            sqlx::query_scalar("SELECT expires_at FROM dispatch_leases WHERE lease_id = $1")
                .bind(&claimed.lease_id)
                .fetch_one(db.pool())
                .await
                .expect("expires");
        assert_eq!(actual, expired_at);
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn heartbeat_extends_unexpired_acked_lease() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    submitted_task(db, &environment_id).await;
    register(db, &environment_id, &worker_id).await;
    let claimed = db
        .claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
        .await
        .expect("claim")
        .expect("work");
    db.ack_lease(
        &environment_id,
        &worker_id,
        &claimed.lease_id,
        true,
        db.clock().now(),
    )
    .await
    .expect("ack");
    db.clock().advance(TimeDelta::seconds(10));
    let later = db.clock().now();
    db.heartbeat(&environment_id, &worker_id, later)
        .await
        .expect("heartbeat with acked lease");
    let expires_at: DateTime<Utc> =
        sqlx::query_scalar("SELECT expires_at FROM dispatch_leases WHERE lease_id = $1")
            .bind(&claimed.lease_id)
            .fetch_one(db.pool())
            .await
            .expect("expires");
    assert_eq!(expires_at, later + TimeDelta::seconds(LEASE_TTL_SECS));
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
async fn busy_worker_claim_returns_none() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    submitted_task(db, &environment_id).await;
    submitted_task(db, &environment_id).await;
    register(db, &environment_id, &worker_id).await;
    db.claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
        .await
        .expect("first")
        .expect("work");
    let second = db
        .claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
        .await
        .expect("busy");
    assert!(second.is_none());
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn ack_true_and_nack_requeue() {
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
    db.ack_lease(
        &environment_id,
        &worker_id,
        &claimed.lease_id,
        true,
        db.clock().now(),
    )
    .await
    .expect("ack");
    let status: String =
        sqlx::query_scalar("SELECT status FROM build_attempts WHERE attempt_id = $1")
            .bind(&submitted.attempt_id)
            .fetch_one(db.pool())
            .await
            .expect("status");
    assert_eq!(status, "running");
    let err = db
        .ack_lease(
            &environment_id,
            &worker_id,
            &claimed.lease_id,
            false,
            db.clock().now(),
        )
        .await
        .expect_err("nack after ack");
    assert_eq!(err.code(), ErrorEnvelope::CONFLICT);

    let environment_id = unique("env");
    let worker_id = unique("worker");
    let submitted = submitted_task(db, &environment_id).await;
    register(db, &environment_id, &worker_id).await;
    let claimed = db
        .claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
        .await
        .expect("claim")
        .expect("work");
    db.ack_lease(
        &environment_id,
        &worker_id,
        &claimed.lease_id,
        false,
        db.clock().now(),
    )
    .await
    .expect("nack");
    let status: String =
        sqlx::query_scalar("SELECT status FROM build_attempts WHERE attempt_id = $1")
            .bind(&submitted.attempt_id)
            .fetch_one(db.pool())
            .await
            .expect("status");
    assert_eq!(status, "pending");
    let worker_b = unique("worker");
    register(db, &environment_id, &worker_b).await;
    let again = db
        .claim_next_pending_attempt(&environment_id, &worker_b, db.clock().now())
        .await
        .expect("reclaim")
        .expect("work");
    assert_eq!(again.attempt_id, submitted.attempt_id);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn complete_success_and_wrong_worker_is_stale() {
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
        .complete_attempt(CompleteAttempt {
            environment_id: environment_id.clone(),
            worker_id: unique("other"),
            lease_id: claimed.lease_id.clone(),
            success: true,
            exit_code: Some(0),
            request_id: unique("req"),
            actor: unique("actor"),
            now: db.clock().now(),
        })
        .await
        .expect_err("wrong worker");
    assert_eq!(err.code(), ErrorEnvelope::STALE_LEASE);
    let status: String = sqlx::query_scalar("SELECT status FROM tasks WHERE task_id = $1")
        .bind(&submitted.task_id)
        .fetch_one(db.pool())
        .await
        .expect("task");
    assert_eq!(status, "running");
    db.complete_attempt(CompleteAttempt {
        environment_id: environment_id.clone(),
        worker_id: worker_id.clone(),
        lease_id: claimed.lease_id,
        success: true,
        exit_code: Some(0),
        request_id: unique("req"),
        actor: unique("actor"),
        now: db.clock().now(),
    })
    .await
    .expect("complete");
    let task = db
        .get_task(&environment_id, &submitted.task_id)
        .await
        .expect("task");
    assert_eq!(task.status, "succeeded");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn expire_batch_has_more_and_updates_task() {
    let fx = store().await;
    let db = &fx.db;
    drain_expired_leases(db).await;
    let environment_id = unique("env");
    let mut task_ids = Vec::new();
    for _ in 0..3 {
        let worker_id = unique("worker");
        let submitted = submitted_task(db, &environment_id).await;
        task_ids.push(submitted.task_id);
        register(db, &environment_id, &worker_id).await;
        db.claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
            .await
            .expect("claim")
            .expect("work");
    }
    let before = db
        .get_task(&environment_id, &task_ids[0])
        .await
        .expect("before");
    db.clock().advance(TimeDelta::seconds(LEASE_TTL_SECS + 1));
    let first = db
        .expire_leases(db.clock().now(), ExpireLeasesQuery { limit: Some(2) })
        .await
        .expect("expire 1");
    assert_eq!(first.expired, 2);
    assert!(first.has_more);
    let second = db
        .expire_leases(db.clock().now(), ExpireLeasesQuery { limit: Some(2) })
        .await
        .expect("expire 2");
    assert_eq!(second.expired, 1);
    assert!(!second.has_more);
    let after = db
        .get_task(&environment_id, &before.task_id)
        .await
        .expect("after");
    assert_eq!(after.status, "accepted");
    assert!(after.updated_at > before.updated_at);
    let pending: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM build_attempts
         WHERE environment_id = $1 AND status = 'pending'",
    )
    .bind(&environment_id)
    .fetch_one(db.pool())
    .await
    .expect("pending");
    assert_eq!(pending, 3);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn expire_limit_out_of_range_is_invalid() {
    let fx = store().await;
    let db = &fx.db;
    let err = db
        .expire_leases(db.clock().now(), ExpireLeasesQuery { limit: Some(0) })
        .await
        .expect_err("zero");
    assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
    let err = db
        .expire_leases(db.clock().now(), ExpireLeasesQuery { limit: Some(101) })
        .await
        .expect_err("101");
    assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn disconnect_does_not_change_lease() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    submitted_task(db, &environment_id).await;
    register(db, &environment_id, &worker_id).await;
    let claimed = db
        .claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
        .await
        .expect("claim")
        .expect("work");
    db.disconnect(&environment_id, &worker_id, db.clock().now())
        .await
        .expect("disconnect");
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
async fn session_fence_only_disconnects_sessions_without_changing_lease_or_attempt() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    let submitted = submitted_task(db, &environment_id).await;
    let session_id = register(db, &environment_id, &worker_id).await;
    let claimed = db
        .claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
        .await
        .expect("claim")
        .expect("work");

    db.mark_connected_sessions_disconnected()
        .await
        .expect("session fence");

    let session: String =
        sqlx::query_scalar("SELECT status FROM worker_sessions WHERE session_id = $1")
            .bind(session_id)
            .fetch_one(db.pool())
            .await
            .expect("session");
    assert_eq!(session, "disconnected");
    let lease: String =
        sqlx::query_scalar("SELECT status FROM dispatch_leases WHERE lease_id = $1")
            .bind(&claimed.lease_id)
            .fetch_one(db.pool())
            .await
            .expect("lease");
    assert_eq!(lease, "claimed");
    let attempt: String =
        sqlx::query_scalar("SELECT status FROM build_attempts WHERE attempt_id = $1")
            .bind(&submitted.attempt_id)
            .fetch_one(db.pool())
            .await
            .expect("attempt");
    assert_eq!(attempt, "leased");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn revoke_supersedes_lease_and_requeues() {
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
    let before: DateTime<Utc> =
        sqlx::query_scalar("SELECT updated_at FROM build_attempts WHERE attempt_id = $1")
            .bind(&submitted.attempt_id)
            .fetch_one(db.pool())
            .await
            .expect("before");
    db.clock().advance(TimeDelta::seconds(1));
    db.revoke(
        &environment_id,
        &worker_id,
        &unique("req"),
        &unique("actor"),
        db.clock().now(),
    )
    .await
    .expect("revoke");
    let lease: String =
        sqlx::query_scalar("SELECT status FROM dispatch_leases WHERE lease_id = $1")
            .bind(&claimed.lease_id)
            .fetch_one(db.pool())
            .await
            .expect("lease");
    assert_eq!(lease, "superseded");
    let attempt: (String, DateTime<Utc>) =
        sqlx::query_as("SELECT status, updated_at FROM build_attempts WHERE attempt_id = $1")
            .bind(&submitted.attempt_id)
            .fetch_one(db.pool())
            .await
            .expect("attempt");
    assert_eq!(attempt.0, "pending");
    assert!(attempt.1 > before);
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
        .complete_attempt(CompleteAttempt {
            environment_id: environment_id.clone(),
            worker_id: worker_id.clone(),
            lease_id: l1.lease_id,
            success: true,
            exit_code: Some(0),
            request_id: unique("req"),
            actor: unique("actor"),
            now: db.clock().now(),
        })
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
    let attempt_status: String =
        sqlx::query_scalar("SELECT status FROM build_attempts WHERE attempt_id = $1")
            .bind(&submitted.attempt_id)
            .fetch_one(db.pool())
            .await
            .expect("attempt");
    assert_eq!(attempt_status, "leased");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn finalized_cursor_expires_failed_without_pending_window() {
    let fx = store().await;
    let db = &fx.db;
    drain_expired_leases(db).await;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    let submitted = submitted_task(db, &environment_id).await;
    register(db, &environment_id, &worker_id).await;
    let claimed = db
        .claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
        .await
        .expect("claim")
        .expect("work");
    db.init_log_cursor(&environment_id, &claimed.attempt_id)
        .await
        .expect("init cursor");
    let manifest_key = format!("{environment_id}/{}/log/manifest.json", claimed.attempt_id);
    sqlx::query(
        "UPDATE build_log_cursors
         SET status = 'complete', latest_committed_sequence = 1, manifest_object_key = $3
         WHERE attempt_id = $1 AND environment_id = $2",
    )
    .bind(&claimed.attempt_id)
    .bind(&environment_id)
    .bind(&manifest_key)
    .execute(db.pool())
    .await
    .expect("finalized cursor");
    let other_worker = unique("worker");
    register(db, &environment_id, &other_worker).await;
    db.clock().advance(TimeDelta::seconds(LEASE_TTL_SECS + 1));
    let mut txn = db.begin().await.expect("begin");
    db.expire_leases_in_txn(
        &mut txn,
        db.clock().now(),
        ExpireLeasesQuery { limit: Some(10) },
    )
    .await
    .expect("expire");
    assert!(
        db.claim_next_pending_attempt(&environment_id, &other_worker, db.clock().now())
            .await
            .expect("claim before commit")
            .is_none()
    );
    txn.commit().await.expect("commit");
    assert!(
        db.claim_next_pending_attempt(&environment_id, &other_worker, db.clock().now())
            .await
            .expect("claim after commit")
            .is_none()
    );
    let attempt_status: String =
        sqlx::query_scalar("SELECT status FROM build_attempts WHERE attempt_id = $1")
            .bind(&claimed.attempt_id)
            .fetch_one(db.pool())
            .await
            .expect("attempt");
    assert_eq!(attempt_status, "failed");
    let task = db
        .get_task(&environment_id, &submitted.task_id)
        .await
        .expect("task");
    assert_eq!(task.status, "failed");
    let lease_status: String =
        sqlx::query_scalar("SELECT status FROM dispatch_leases WHERE lease_id = $1")
            .bind(&claimed.lease_id)
            .fetch_one(db.pool())
            .await
            .expect("lease");
    assert_eq!(lease_status, "expired");
}
