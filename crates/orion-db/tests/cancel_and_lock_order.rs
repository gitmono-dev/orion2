use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::{TimeDelta, TimeZone, Utc};
use orion_contracts::{ErrorEnvelope, LogManifestObjectKey};
use orion_db::{
    CancelTask, Clock, CompleteAttempt, ExpireLeasesQuery, FinalizeLogCursor, FrozenClock,
    LEASE_TTL_SECS, OrionDb, RandomIdGenerator, RegisterSession, SubmitTask, UpsertTargetStatus,
    connect, migrate,
};
use orion_test_support::InfraSession;
use sqlx::PgPool;
use tokio::sync::{Barrier, Mutex, OnceCell};

static MIGRATED: OnceCell<()> = OnceCell::const_new();
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static TEST_LOCK: Mutex<()> = Mutex::const_new(());

struct Fixture {
    _guard: tokio::sync::MutexGuard<'static, ()>,
    db: Arc<OrionDb<FrozenClock, RandomIdGenerator>>,
}

struct RunningTask {
    environment_id: String,
    task_id: String,
    attempt_id: String,
    worker_id: String,
    lease_id: String,
}

fn unique(prefix: &str) -> String {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    format!("int27{prefix}{n:06}{nanos}")
}

async fn ensure_migrated() {
    MIGRATED
        .get_or_init(|| async {
            let session = InfraSession::from_env().expect("test infra must be ready");
            let pool = open_pool(&session).await;
            migrate(&pool).await.expect("apply migrations");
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

fn make_db(pool: PgPool) -> Arc<OrionDb<FrozenClock, RandomIdGenerator>> {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let clock = FrozenClock::new(
        Utc.timestamp_opt(1_950_000_000 + (n as i64) * 3_600, 0)
            .single()
            .expect("unique frozen time"),
    );
    Arc::new(OrionDb::new(pool, clock, RandomIdGenerator))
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

async fn seed_running_task(db: &OrionDb<FrozenClock, RandomIdGenerator>) -> RunningTask {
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
    db.register_session(RegisterSession {
        environment_id: environment_id.clone(),
        worker_id: worker_id.clone(),
        hostname: unique("host"),
        credential_id: unique("cred"),
        request_id: unique("req"),
        actor: unique("actor"),
    })
    .await
    .expect("register");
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
    db.init_log_cursor(&environment_id, &submitted.attempt_id)
        .await
        .expect("init cursor");
    RunningTask {
        environment_id,
        task_id: submitted.task_id,
        attempt_id: submitted.attempt_id,
        worker_id,
        lease_id: claimed.lease_id,
    }
}

async fn pg_deadlock_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT deadlocks FROM pg_stat_database WHERE datname = current_database()")
        .fetch_one(pool)
        .await
        .expect("pg_stat_database deadlocks")
}

/// Waits until PostgreSQL reports at least `expected` active sessions directly or transitively
/// blocked on ungranted locks held by `holder_pid` (accounting for PostgreSQL's FIFO tuple-lock
/// queue where waiter #2+ blocks on waiter #1's tuple lock while waiter #1 blocks on `holder_pid`).
async fn wait_for_blocked_lock_waiters(pool: &PgPool, holder_pid: i32, expected: i64) {
    for _ in 0..100 {
        let waiting: i64 = sqlx::query_scalar(
            "WITH RECURSIVE blocked(pid) AS (
                 SELECT l.pid
                 FROM pg_locks l
                 WHERE NOT l.granted
                   AND $1 = ANY(pg_blocking_pids(l.pid))
                 UNION
                 SELECT l.pid
                 FROM pg_locks l
                 JOIN blocked b ON b.pid = ANY(pg_blocking_pids(l.pid))
                 WHERE NOT l.granted
             )
             SELECT count(DISTINCT pid) FROM blocked",
        )
        .bind(holder_pid)
        .fetch_one(pool)
        .await
        .expect("pg_locks transitive blocking pids query");
        if waiting >= expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {expected} PostgreSQL lock waiters blocked by pid {holder_pid}");
}

async fn event_counts(pool: &PgPool, environment_id: &str, task_id: &str) -> (i64, i64) {
    let lifecycle: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM lifecycle_events
         WHERE environment_id = $1 AND task_id = $2 AND event_type = 'task.cancelled'",
    )
    .bind(environment_id)
    .bind(task_id)
    .fetch_one(pool)
    .await
    .expect("lifecycle count");
    let audit: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events
         WHERE environment_id = $1 AND resource_id = $2 AND action = 'task.cancel'",
    )
    .bind(environment_id)
    .bind(task_id)
    .fetch_one(pool)
    .await
    .expect("audit count");
    (lifecycle, audit)
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn cancel_task_basic_not_found_cross_env_and_terminal_conflict() {
    let fx = store().await;
    let db = &fx.db;

    // 1. Cancel an accepted (unclaimed) task -> cancelled, no active lease.
    let env_accepted = unique("env");
    let accepted = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: env_accepted.clone(),
            idempotency_key: unique("idem"),
            targets: vec!["//app:lib".to_owned()],
            source: None,
            request_id: unique("req"),
            actor: unique("actor"),
        })
        .await
        .expect("submit accepted");
    let res = db
        .cancel_task(CancelTask {
            environment_id: env_accepted.clone(),
            task_id: accepted.task_id.clone(),
            request_id: unique("req"),
            actor: unique("actor"),
        })
        .await
        .expect("cancel accepted");
    assert_eq!(res.task_id, accepted.task_id);
    assert_eq!(
        res.attempt_id.as_deref(),
        Some(accepted.attempt_id.as_str())
    );
    assert_eq!(res.status, "cancelled");
    assert!(res.cancelled_lease.is_none());
    assert_eq!(
        db.get_task(&env_accepted, &accepted.task_id)
            .await
            .expect("task")
            .status,
        "cancelled"
    );
    assert_eq!(
        db.get_latest_attempt(&env_accepted, &accepted.task_id)
            .await
            .expect("attempt")
            .status,
        "cancelled"
    );
    assert_eq!(
        event_counts(db.pool(), &env_accepted, &accepted.task_id).await,
        (1, 1)
    );

    // 2. Cancelling an already-cancelled task returns Conflict with zero extra events.
    let err = db
        .cancel_task(CancelTask {
            environment_id: env_accepted.clone(),
            task_id: accepted.task_id.clone(),
            request_id: unique("req"),
            actor: unique("actor"),
        })
        .await
        .expect_err("re-cancel conflict");
    assert_eq!(err.code(), ErrorEnvelope::CONFLICT);
    assert_eq!(
        event_counts(db.pool(), &env_accepted, &accepted.task_id).await,
        (1, 1)
    );

    // 3. Missing task and cross-environment task return NotFound.
    let missing = db
        .cancel_task(CancelTask {
            environment_id: env_accepted.clone(),
            task_id: unique("missing"),
            request_id: unique("req"),
            actor: unique("actor"),
        })
        .await
        .expect_err("missing");
    assert_eq!(missing.code(), ErrorEnvelope::NOT_FOUND);

    let cross_env = db
        .cancel_task(CancelTask {
            environment_id: unique("otherenv"),
            task_id: accepted.task_id.clone(),
            request_id: unique("req"),
            actor: unique("actor"),
        })
        .await
        .expect_err("cross env");
    assert_eq!(cross_env.code(), ErrorEnvelope::NOT_FOUND);

    // 4. Cancel a running task releases its active lease and returns CancelledLeaseInfo.
    let running = seed_running_task(db).await;
    let cancelled = db
        .cancel_task(CancelTask {
            environment_id: running.environment_id.clone(),
            task_id: running.task_id.clone(),
            request_id: unique("req"),
            actor: unique("actor"),
        })
        .await
        .expect("cancel running");
    assert_eq!(cancelled.status, "cancelled");
    assert_eq!(
        cancelled.attempt_id.as_deref(),
        Some(running.attempt_id.as_str())
    );
    let lease_info = cancelled.cancelled_lease.expect("cancelled lease info");
    assert_eq!(lease_info.worker_id, running.worker_id);
    assert_eq!(lease_info.attempt_id, running.attempt_id);
    assert_eq!(lease_info.lease_id, running.lease_id);

    let lease_status: String =
        sqlx::query_scalar("SELECT status FROM dispatch_leases WHERE lease_id = $1")
            .bind(&running.lease_id)
            .fetch_one(db.pool())
            .await
            .expect("lease status");
    assert_eq!(lease_status, "released");
    let attempt = db
        .get_latest_attempt(&running.environment_id, &running.task_id)
        .await
        .expect("attempt");
    assert_eq!(attempt.status, "cancelled");
    assert!(attempt.lease_id.is_none());
    assert!(attempt.worker_id.is_none());
    assert!(attempt.completed_at.is_some());
    assert_eq!(
        event_counts(db.pool(), &running.environment_id, &running.task_id).await,
        (1, 1)
    );

    // 5. Completed (succeeded/failed) tasks return Conflict with zero cancel events.
    for success in [true, false] {
        let done_task = seed_running_task(db).await;
        db.complete_attempt(CompleteAttempt {
            environment_id: done_task.environment_id.clone(),
            worker_id: done_task.worker_id.clone(),
            lease_id: done_task.lease_id.clone(),
            success,
            exit_code: Some(if success { 0 } else { 1 }),
            request_id: unique("req"),
            actor: unique("actor"),
            now: db.clock().now(),
        })
        .await
        .expect("complete");
        let err = db
            .cancel_task(CancelTask {
                environment_id: done_task.environment_id.clone(),
                task_id: done_task.task_id.clone(),
                request_id: unique("req"),
                actor: unique("actor"),
            })
            .await
            .expect_err("terminal conflict");
        assert_eq!(err.code(), ErrorEnvelope::CONFLICT);
        assert_eq!(
            event_counts(db.pool(), &done_task.environment_id, &done_task.task_id).await,
            (0, 0)
        );
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn cancel_then_late_worker_writes_return_stale_lease_and_expire_skips() {
    let fx = store().await;
    let db = &fx.db;

    let running = seed_running_task(db).await;
    db.cancel_task(CancelTask {
        environment_id: running.environment_id.clone(),
        task_id: running.task_id.clone(),
        request_id: unique("req"),
        actor: unique("actor"),
    })
    .await
    .expect("cancel");

    let complete_err = db
        .complete_attempt(CompleteAttempt {
            environment_id: running.environment_id.clone(),
            worker_id: running.worker_id.clone(),
            lease_id: running.lease_id.clone(),
            success: true,
            exit_code: Some(0),
            request_id: unique("req"),
            actor: unique("actor"),
            now: db.clock().now(),
        })
        .await
        .expect_err("complete after cancel");
    assert_eq!(complete_err.code(), ErrorEnvelope::STALE_LEASE);

    let target_err = db
        .upsert_target_status(UpsertTargetStatus {
            environment_id: running.environment_id.clone(),
            attempt_id: running.attempt_id.clone(),
            lease_id: running.lease_id.clone(),
            worker_id: running.worker_id.clone(),
            target_path: "//app:lib".to_owned(),
            target_package: "app".to_owned(),
            target_name: "lib".to_owned(),
            target_configuration: "cfg".to_owned(),
            category: "build".to_owned(),
            identifier: "id".to_owned(),
            action: "compile".to_owned(),
            status: "running".to_owned(),
        })
        .await
        .expect_err("target_status after cancel");
    assert_eq!(target_err.code(), ErrorEnvelope::STALE_LEASE);

    let output_err = db
        .validate_active_lease_for_output(
            &running.environment_id,
            &running.worker_id,
            &running.lease_id,
            &running.attempt_id,
            db.clock().now(),
        )
        .await
        .expect_err("output lease after cancel");
    assert_eq!(output_err.code(), ErrorEnvelope::STALE_LEASE);

    // Advance past lease TTL and run expire_leases; cancelled task must remain cancelled & untouched.
    let future = db.clock().now() + TimeDelta::seconds(LEASE_TTL_SECS + 60);
    let _ = db
        .expire_leases(future, ExpireLeasesQuery { limit: Some(100) })
        .await
        .expect("expire leases");

    let task = db
        .get_task(&running.environment_id, &running.task_id)
        .await
        .expect("task");
    assert_eq!(task.status, "cancelled");
    let lease_status: String =
        sqlx::query_scalar("SELECT status FROM dispatch_leases WHERE lease_id = $1")
            .bind(&running.lease_id)
            .fetch_one(db.pool())
            .await
            .expect("lease status");
    assert_eq!(lease_status, "released");
    let expired_events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM lifecycle_events
         WHERE environment_id = $1 AND task_id = $2 AND event_type = 'lease.expired'",
    )
    .bind(&running.environment_id)
    .bind(&running.task_id)
    .fetch_one(db.pool())
    .await
    .expect("expired events");
    assert_eq!(expired_events, 0);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn barrier_collision_cancel_vs_complete_and_target_status_zero_deadlocks() {
    let fx = store().await;
    let db = Arc::clone(&fx.db);
    let deadlocks_before = pg_deadlock_count(db.pool()).await;

    let mut cancel_won = 0usize;
    let mut complete_won = 0usize;

    // Deterministic interleaving A: cancel_task holds locks while complete_attempt and
    // upsert_target_status actively block on PostgreSQL row locks (`pg_locks WHERE NOT granted`).
    {
        let running = seed_running_task(&db).await;
        let mut cancel_txn = db.begin().await.expect("begin cancel");
        let holder_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *cancel_txn)
            .await
            .expect("holder pid");
        db.cancel_task_in_txn(
            &mut cancel_txn,
            CancelTask {
                environment_id: running.environment_id.clone(),
                task_id: running.task_id.clone(),
                request_id: unique("req"),
                actor: unique("actor"),
            },
        )
        .await
        .expect("cancel_task_in_txn");

        let barrier = Arc::new(Barrier::new(3));
        let db_complete = Arc::clone(&db);
        let b_complete = Arc::clone(&barrier);
        let env_k = running.environment_id.clone();
        let worker_k = running.worker_id.clone();
        let lease_k = running.lease_id.clone();
        let now_k = db.clock().now();
        let complete_handle = tokio::spawn(async move {
            b_complete.wait().await;
            db_complete
                .complete_attempt(CompleteAttempt {
                    environment_id: env_k,
                    worker_id: worker_k,
                    lease_id: lease_k,
                    success: true,
                    exit_code: Some(0),
                    request_id: unique("req"),
                    actor: unique("actor"),
                    now: now_k,
                })
                .await
        });

        let db_target = Arc::clone(&db);
        let b_target = Arc::clone(&barrier);
        let env_t = running.environment_id.clone();
        let att_t = running.attempt_id.clone();
        let lease_t = running.lease_id.clone();
        let worker_t = running.worker_id.clone();
        let target_handle = tokio::spawn(async move {
            b_target.wait().await;
            db_target
                .upsert_target_status(UpsertTargetStatus {
                    environment_id: env_t,
                    attempt_id: att_t,
                    lease_id: lease_t,
                    worker_id: worker_t,
                    target_path: "//app:lib".to_owned(),
                    target_package: "app".to_owned(),
                    target_name: "lib".to_owned(),
                    target_configuration: "cfg".to_owned(),
                    category: "build".to_owned(),
                    identifier: "det-a".to_owned(),
                    action: "compile".to_owned(),
                    status: "running".to_owned(),
                })
                .await
        });

        barrier.wait().await;
        wait_for_blocked_lock_waiters(db.pool(), holder_pid, 2).await;
        cancel_txn.commit().await.expect("commit cancel");

        let complete_err = complete_handle
            .await
            .expect("complete join")
            .expect_err("complete must fail with STALE_LEASE");
        assert_eq!(complete_err.code(), ErrorEnvelope::STALE_LEASE);
        let target_err = target_handle
            .await
            .expect("target join")
            .expect_err("target_status must fail with STALE_LEASE");
        assert_eq!(target_err.code(), ErrorEnvelope::STALE_LEASE);
        assert_eq!(
            db.get_task(&running.environment_id, &running.task_id)
                .await
                .expect("task")
                .status,
            "cancelled"
        );
        cancel_won += 1;
    }

    // Deterministic interleaving B: complete_attempt holds locks while cancel_task and
    // upsert_target_status actively block on PostgreSQL row locks (`pg_locks WHERE NOT granted`).
    {
        let running = seed_running_task(&db).await;
        let mut complete_txn = db.begin().await.expect("begin complete");
        let holder_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *complete_txn)
            .await
            .expect("holder pid");
        db.complete_in_txn(
            &mut complete_txn,
            CompleteAttempt {
                environment_id: running.environment_id.clone(),
                worker_id: running.worker_id.clone(),
                lease_id: running.lease_id.clone(),
                success: true,
                exit_code: Some(0),
                request_id: unique("req"),
                actor: unique("actor"),
                now: db.clock().now(),
            },
        )
        .await
        .expect("complete_in_txn");

        let barrier = Arc::new(Barrier::new(3));
        let db_cancel = Arc::clone(&db);
        let b_cancel = Arc::clone(&barrier);
        let env_c = running.environment_id.clone();
        let task_c = running.task_id.clone();
        let cancel_handle = tokio::spawn(async move {
            b_cancel.wait().await;
            db_cancel
                .cancel_task(CancelTask {
                    environment_id: env_c,
                    task_id: task_c,
                    request_id: unique("req"),
                    actor: unique("actor"),
                })
                .await
        });

        let db_target = Arc::clone(&db);
        let b_target = Arc::clone(&barrier);
        let env_t = running.environment_id.clone();
        let att_t = running.attempt_id.clone();
        let lease_t = running.lease_id.clone();
        let worker_t = running.worker_id.clone();
        let target_handle = tokio::spawn(async move {
            b_target.wait().await;
            db_target
                .upsert_target_status(UpsertTargetStatus {
                    environment_id: env_t,
                    attempt_id: att_t,
                    lease_id: lease_t,
                    worker_id: worker_t,
                    target_path: "//app:lib".to_owned(),
                    target_package: "app".to_owned(),
                    target_name: "lib".to_owned(),
                    target_configuration: "cfg".to_owned(),
                    category: "build".to_owned(),
                    identifier: "det-b".to_owned(),
                    action: "compile".to_owned(),
                    status: "running".to_owned(),
                })
                .await
        });

        barrier.wait().await;
        wait_for_blocked_lock_waiters(db.pool(), holder_pid, 2).await;
        complete_txn.commit().await.expect("commit complete");

        let cancel_err = cancel_handle
            .await
            .expect("cancel join")
            .expect_err("cancel must fail with CONFLICT");
        assert_eq!(cancel_err.code(), ErrorEnvelope::CONFLICT);
        let target_err = target_handle
            .await
            .expect("target join")
            .expect_err("target_status must fail with STALE_LEASE");
        assert_eq!(target_err.code(), ErrorEnvelope::STALE_LEASE);
        assert_eq!(
            db.get_task(&running.environment_id, &running.task_id)
                .await
                .expect("task")
                .status,
            "succeeded"
        );
        assert_eq!(
            event_counts(db.pool(), &running.environment_id, &running.task_id).await,
            (0, 0)
        );
        complete_won += 1;
    }

    // Concurrent Barrier race rounds across all three operations.
    for round in 0..16 {
        let running = seed_running_task(&db).await;
        let barrier = Arc::new(Barrier::new(3));

        let db_cancel = Arc::clone(&db);
        let b_cancel = Arc::clone(&barrier);
        let env_c = running.environment_id.clone();
        let task_c = running.task_id.clone();
        let cancel_handle = tokio::spawn(async move {
            b_cancel.wait().await;
            db_cancel
                .cancel_task(CancelTask {
                    environment_id: env_c,
                    task_id: task_c,
                    request_id: unique("req"),
                    actor: unique("actor"),
                })
                .await
        });

        let db_complete = Arc::clone(&db);
        let b_complete = Arc::clone(&barrier);
        let env_k = running.environment_id.clone();
        let worker_k = running.worker_id.clone();
        let lease_k = running.lease_id.clone();
        let now_k = db.clock().now();
        let complete_handle = tokio::spawn(async move {
            b_complete.wait().await;
            db_complete
                .complete_attempt(CompleteAttempt {
                    environment_id: env_k,
                    worker_id: worker_k,
                    lease_id: lease_k,
                    success: true,
                    exit_code: Some(0),
                    request_id: unique("req"),
                    actor: unique("actor"),
                    now: now_k,
                })
                .await
        });

        let db_target = Arc::clone(&db);
        let b_target = Arc::clone(&barrier);
        let env_t = running.environment_id.clone();
        let att_t = running.attempt_id.clone();
        let lease_t = running.lease_id.clone();
        let worker_t = running.worker_id.clone();
        let target_handle = tokio::spawn(async move {
            b_target.wait().await;
            db_target
                .upsert_target_status(UpsertTargetStatus {
                    environment_id: env_t,
                    attempt_id: att_t,
                    lease_id: lease_t,
                    worker_id: worker_t,
                    target_path: "//app:lib".to_owned(),
                    target_package: "app".to_owned(),
                    target_name: "lib".to_owned(),
                    target_configuration: "cfg".to_owned(),
                    category: "build".to_owned(),
                    identifier: format!("round-{round}"),
                    action: "compile".to_owned(),
                    status: "running".to_owned(),
                })
                .await
        });

        let (cancel_res, complete_res, target_res) =
            tokio::join!(cancel_handle, complete_handle, target_handle);
        let cancel_res = cancel_res.expect("cancel join");
        let complete_res = complete_res.expect("complete join");
        let target_res = target_res.expect("target join");

        if let Err(err) = &target_res {
            assert_eq!(
                err.code(),
                ErrorEnvelope::STALE_LEASE,
                "target_status unexpected error in round {round}: {err:?}"
            );
        }

        match (&cancel_res, &complete_res) {
            (Ok(_), Err(err)) => {
                assert_eq!(
                    err.code(),
                    ErrorEnvelope::STALE_LEASE,
                    "complete must get STALE_LEASE when cancel wins (round {round}): {err:?}"
                );
                let task = db
                    .get_task(&running.environment_id, &running.task_id)
                    .await
                    .expect("task");
                assert_eq!(task.status, "cancelled");
                cancel_won += 1;
            }
            (Err(err), Ok(())) => {
                assert_eq!(
                    err.code(),
                    ErrorEnvelope::CONFLICT,
                    "cancel must get CONFLICT when complete wins (round {round}): {err:?}"
                );
                let task = db
                    .get_task(&running.environment_id, &running.task_id)
                    .await
                    .expect("task");
                assert_eq!(task.status, "succeeded");
                assert_eq!(
                    event_counts(db.pool(), &running.environment_id, &running.task_id).await,
                    (0, 0)
                );
                complete_won += 1;
            }
            other => {
                panic!("non-linearizable outcome in round {round}: {other:?}");
            }
        }
    }

    assert!(
        cancel_won >= 1,
        "cancel must win in at least one interleaving"
    );
    assert!(
        complete_won >= 1,
        "complete must win in at least one interleaving"
    );
    assert_eq!(cancel_won + complete_won, 18);
    let deadlocks_after = pg_deadlock_count(db.pool()).await;
    assert_eq!(
        deadlocks_after, deadlocks_before,
        "PostgreSQL reported deadlocks during cancel vs complete/target_status barrier collision"
    );
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn barrier_collision_cancel_vs_output_and_expire_leases_zero_deadlocks() {
    let fx = store().await;
    let db = Arc::clone(&fx.db);
    let deadlocks_before = pg_deadlock_count(db.pool()).await;

    // Deterministic interleaving A: cancel_task holds locks while output lease validation,
    // log finalization, and expire_leases all block on PostgreSQL row locks.
    {
        let running = seed_running_task(&db).await;
        db.advance_committed_sequence(&running.environment_id, &running.attempt_id, 1)
            .await
            .expect("seq 1");
        let now = db.clock().now();
        let expire_now = now + TimeDelta::seconds(LEASE_TTL_SECS + 5);
        let manifest_key = LogManifestObjectKey {
            environment_id: running.environment_id.clone(),
            attempt_id: running.attempt_id.clone(),
        }
        .to_key();

        let mut cancel_txn = db.begin().await.expect("begin cancel");
        let holder_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *cancel_txn)
            .await
            .expect("holder pid");
        db.cancel_task_in_txn(
            &mut cancel_txn,
            CancelTask {
                environment_id: running.environment_id.clone(),
                task_id: running.task_id.clone(),
                request_id: unique("req"),
                actor: unique("actor"),
            },
        )
        .await
        .expect("cancel_task_in_txn");

        let barrier = Arc::new(Barrier::new(4));
        let db_out = Arc::clone(&db);
        let b_out = Arc::clone(&barrier);
        let env_o = running.environment_id.clone();
        let worker_o = running.worker_id.clone();
        let lease_o = running.lease_id.clone();
        let att_o = running.attempt_id.clone();
        let out_handle = tokio::spawn(async move {
            b_out.wait().await;
            db_out
                .validate_active_lease_for_output(&env_o, &worker_o, &lease_o, &att_o, now)
                .await
        });

        let db_fin = Arc::clone(&db);
        let b_fin = Arc::clone(&barrier);
        let env_f = running.environment_id.clone();
        let worker_f = running.worker_id.clone();
        let lease_f = running.lease_id.clone();
        let att_f = running.attempt_id.clone();
        let fin_handle = tokio::spawn(async move {
            b_fin.wait().await;
            db_fin
                .finalize_log_cursor(FinalizeLogCursor {
                    environment_id: env_f,
                    worker_id: worker_f,
                    lease_id: lease_f,
                    attempt_id: att_f,
                    manifest_object_key: manifest_key,
                    expected_last_sequence: 1,
                    now,
                })
                .await
        });

        let db_exp = Arc::clone(&db);
        let b_exp = Arc::clone(&barrier);
        let exp_handle = tokio::spawn(async move {
            b_exp.wait().await;
            db_exp
                .expire_leases(expire_now, ExpireLeasesQuery { limit: Some(100) })
                .await
        });

        barrier.wait().await;
        wait_for_blocked_lock_waiters(db.pool(), holder_pid, 3).await;
        cancel_txn.commit().await.expect("commit cancel");

        let out_err = out_handle
            .await
            .expect("out join")
            .expect_err("output must fail with STALE_LEASE");
        assert_eq!(out_err.code(), ErrorEnvelope::STALE_LEASE);
        let fin_err = fin_handle
            .await
            .expect("fin join")
            .expect_err("finalize must fail with STALE_LEASE");
        assert_eq!(fin_err.code(), ErrorEnvelope::STALE_LEASE);
        exp_handle
            .await
            .expect("exp join")
            .expect("expire must succeed while skipping cancelled task");
        assert_eq!(
            db.get_task(&running.environment_id, &running.task_id)
                .await
                .expect("task")
                .status,
            "cancelled"
        );
    }

    // Deterministic interleaving B: expire_leases_in_txn (with finalized cursor -> task failed)
    // holds locks while cancel_task and validate_active_lease_for_output actively block on row locks.
    {
        let running = seed_running_task(&db).await;
        db.advance_committed_sequence(&running.environment_id, &running.attempt_id, 1)
            .await
            .expect("seq 1");
        let now = db.clock().now();
        let manifest_key = LogManifestObjectKey {
            environment_id: running.environment_id.clone(),
            attempt_id: running.attempt_id.clone(),
        }
        .to_key();
        db.finalize_log_cursor(FinalizeLogCursor {
            environment_id: running.environment_id.clone(),
            worker_id: running.worker_id.clone(),
            lease_id: running.lease_id.clone(),
            attempt_id: running.attempt_id.clone(),
            manifest_object_key: manifest_key,
            expected_last_sequence: 1,
            now,
        })
        .await
        .expect("finalize");

        let expire_now = now + TimeDelta::seconds(LEASE_TTL_SECS + 5);
        let mut expire_txn = db.begin().await.expect("begin expire");
        let holder_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *expire_txn)
            .await
            .expect("holder pid");
        let expired = db
            .expire_leases_in_txn(
                &mut expire_txn,
                expire_now,
                ExpireLeasesQuery { limit: Some(100) },
            )
            .await
            .expect("expire_leases_in_txn");
        assert!(expired.expired >= 1);

        let barrier = Arc::new(Barrier::new(3));
        let db_cancel = Arc::clone(&db);
        let b_cancel = Arc::clone(&barrier);
        let env_c = running.environment_id.clone();
        let task_c = running.task_id.clone();
        let cancel_handle = tokio::spawn(async move {
            b_cancel.wait().await;
            db_cancel
                .cancel_task(CancelTask {
                    environment_id: env_c,
                    task_id: task_c,
                    request_id: unique("req"),
                    actor: unique("actor"),
                })
                .await
        });

        let db_out = Arc::clone(&db);
        let b_out = Arc::clone(&barrier);
        let env_o = running.environment_id.clone();
        let worker_o = running.worker_id.clone();
        let lease_o = running.lease_id.clone();
        let att_o = running.attempt_id.clone();
        let out_handle = tokio::spawn(async move {
            b_out.wait().await;
            db_out
                .validate_active_lease_for_output(&env_o, &worker_o, &lease_o, &att_o, now)
                .await
        });

        barrier.wait().await;
        wait_for_blocked_lock_waiters(db.pool(), holder_pid, 2).await;
        expire_txn.commit().await.expect("commit expire");

        let cancel_err = cancel_handle
            .await
            .expect("cancel join")
            .expect_err("cancel must fail with CONFLICT");
        assert_eq!(cancel_err.code(), ErrorEnvelope::CONFLICT);
        let out_err = out_handle
            .await
            .expect("out join")
            .expect_err("output must fail with STALE_LEASE");
        assert_eq!(out_err.code(), ErrorEnvelope::STALE_LEASE);
        assert_eq!(
            db.get_task(&running.environment_id, &running.task_id)
                .await
                .expect("task")
                .status,
            "failed"
        );
    }

    // Concurrent Barrier race rounds across all four operations.
    for round in 0..16 {
        let running = seed_running_task(&db).await;
        db.advance_committed_sequence(&running.environment_id, &running.attempt_id, 1)
            .await
            .expect("seq 1");

        let now = db.clock().now();
        let expire_now = now + TimeDelta::seconds(LEASE_TTL_SECS + 5);
        let manifest_key = LogManifestObjectKey {
            environment_id: running.environment_id.clone(),
            attempt_id: running.attempt_id.clone(),
        }
        .to_key();

        let barrier = Arc::new(Barrier::new(4));

        let db_cancel = Arc::clone(&db);
        let b_cancel = Arc::clone(&barrier);
        let env_c = running.environment_id.clone();
        let task_c = running.task_id.clone();
        let cancel_handle = tokio::spawn(async move {
            b_cancel.wait().await;
            db_cancel
                .cancel_task(CancelTask {
                    environment_id: env_c,
                    task_id: task_c,
                    request_id: unique("req"),
                    actor: unique("actor"),
                })
                .await
        });

        let db_out = Arc::clone(&db);
        let b_out = Arc::clone(&barrier);
        let env_o = running.environment_id.clone();
        let worker_o = running.worker_id.clone();
        let lease_o = running.lease_id.clone();
        let att_o = running.attempt_id.clone();
        let out_handle = tokio::spawn(async move {
            b_out.wait().await;
            db_out
                .validate_active_lease_for_output(&env_o, &worker_o, &lease_o, &att_o, now)
                .await
        });

        let db_fin = Arc::clone(&db);
        let b_fin = Arc::clone(&barrier);
        let env_f = running.environment_id.clone();
        let worker_f = running.worker_id.clone();
        let lease_f = running.lease_id.clone();
        let att_f = running.attempt_id.clone();
        let fin_handle = tokio::spawn(async move {
            b_fin.wait().await;
            db_fin
                .finalize_log_cursor(FinalizeLogCursor {
                    environment_id: env_f,
                    worker_id: worker_f,
                    lease_id: lease_f,
                    attempt_id: att_f,
                    manifest_object_key: manifest_key,
                    expected_last_sequence: 1,
                    now,
                })
                .await
        });

        let db_exp = Arc::clone(&db);
        let b_exp = Arc::clone(&barrier);
        let exp_handle = tokio::spawn(async move {
            b_exp.wait().await;
            db_exp
                .expire_leases(expire_now, ExpireLeasesQuery { limit: Some(100) })
                .await
        });

        let (cancel_res, out_res, fin_res, exp_res) =
            tokio::join!(cancel_handle, out_handle, fin_handle, exp_handle);
        let cancel_res = cancel_res.expect("cancel join");
        let out_res = out_res.expect("output join");
        let fin_res = fin_res.expect("finalize join");
        let exp_res = exp_res.expect("expire join");

        exp_res.unwrap_or_else(|err| panic!("expire_leases failed in round {round}: {err:?}"));

        if let Err(err) = &out_res {
            assert_eq!(
                err.code(),
                ErrorEnvelope::STALE_LEASE,
                "output lease validation unexpected error in round {round}: {err:?}"
            );
        }
        if let Err(err) = &fin_res {
            assert_eq!(
                err.code(),
                ErrorEnvelope::STALE_LEASE,
                "finalize_log_cursor unexpected error in round {round}: {err:?}"
            );
        }

        let final_task = db
            .get_task(&running.environment_id, &running.task_id)
            .await
            .expect("final task");
        match cancel_res {
            Ok(_) => {
                assert_eq!(
                    final_task.status, "cancelled",
                    "cancel succeeded so task must be cancelled in round {round}"
                );
            }
            Err(err) => {
                assert_eq!(
                    err.code(),
                    ErrorEnvelope::CONFLICT,
                    "cancel unexpected error in round {round}: {err:?}"
                );
                assert_eq!(
                    final_task.status, "failed",
                    "cancel conflict only allowed when expire finalized task as failed (round {round})"
                );
            }
        }
    }

    let deadlocks_after = pg_deadlock_count(db.pool()).await;
    assert_eq!(
        deadlocks_after, deadlocks_before,
        "PostgreSQL reported deadlocks during cancel vs output/finalize/expire barrier collision"
    );
}
