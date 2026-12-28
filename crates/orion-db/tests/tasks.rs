use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::{TimeDelta, TimeZone, Utc};
use orion_contracts::ErrorEnvelope;
use orion_db::{FrozenClock, OrionDb, RandomIdGenerator, RetryTask, SubmitTask, connect, migrate};
use orion_test_support::InfraSession;
use sqlx::PgPool;
use tokio::sync::{Barrier, OnceCell};

static MIGRATED: OnceCell<()> = OnceCell::const_new();
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn unique(prefix: &str) -> String {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    format!("{prefix}{n:016}")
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
    let clock = FrozenClock::new(
        Utc.with_ymd_and_hms(2026, 9, 13, 0, 0, 0)
            .single()
            .expect("fixed time"),
    );
    OrionDb::new(pool, clock, RandomIdGenerator)
}

async fn store() -> OrionDb<FrozenClock, RandomIdGenerator> {
    ensure_migrated().await;
    let session = InfraSession::from_env().expect("test infra must be ready");
    db(open_pool(&session).await)
}

fn submit(environment_id: &str, idempotency_key: &str, targets: &[&str]) -> SubmitTask {
    SubmitTask {
        operation: Default::default(),
        environment_id: environment_id.to_owned(),
        idempotency_key: idempotency_key.to_owned(),
        targets: targets.iter().map(|target| (*target).to_owned()).collect(),
        source: None,
        request_id: unique("req"),
        actor: unique("actor"),
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn ensure_environment_is_idempotent() {
    let db = store().await;
    let environment_id = unique("env");
    db.ensure_environment(&environment_id)
        .await
        .expect("ensure");
    db.ensure_environment(&environment_id)
        .await
        .expect("ensure again");
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM environments WHERE environment_id = $1")
            .bind(&environment_id)
            .fetch_one(db.pool())
            .await
            .expect("count");
    assert_eq!(count, 1);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn submit_is_atomic_and_creates_environment() {
    let db = store().await;
    let environment_id = unique("env");
    let submitted = db
        .submit_task(submit(&environment_id, &unique("idem"), &["//app:lib"]))
        .await
        .expect("submit");
    assert_eq!(submitted.status, "accepted");

    let env_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM environments WHERE environment_id = $1")
            .bind(&environment_id)
            .fetch_one(db.pool())
            .await
            .expect("env");
    assert_eq!(env_count, 1);

    let task = db
        .get_task(&environment_id, &submitted.task_id)
        .await
        .expect("get task");
    assert_eq!(task.status, "accepted");
    assert_eq!(task.request_targets, vec!["//app:lib".to_owned()]);

    let attempt_status: String = sqlx::query_scalar(
        "SELECT status FROM build_attempts WHERE attempt_id = $1 AND environment_id = $2",
    )
    .bind(&submitted.attempt_id)
    .bind(&environment_id)
    .fetch_one(db.pool())
    .await
    .expect("attempt");
    assert_eq!(attempt_status, "pending");

    let lifecycle: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM lifecycle_events
         WHERE environment_id = $1 AND event_type = 'task.accepted'",
    )
    .bind(&environment_id)
    .fetch_one(db.pool())
    .await
    .expect("lifecycle");
    assert_eq!(lifecycle, 1);

    let audit: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events
         WHERE environment_id = $1 AND action = 'task.submit' AND resource_id = $2",
    )
    .bind(&environment_id)
    .bind(&submitted.task_id)
    .fetch_one(db.pool())
    .await
    .expect("audit");
    assert_eq!(audit, 1);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn submit_is_visible_on_a_new_pool() {
    let first = store().await;
    let environment_id = unique("env");
    let key = unique("idem");
    let mut request = submit(&environment_id, &key, &["//app:lib"]);
    request.operation = orion_contracts::TaskOperation::Test;
    let submitted = first.submit_task(request).await.expect("submit");
    let session = InfraSession::from_env().expect("test infra must be ready");
    let other = db(open_pool(&session).await);
    let task = other
        .get_task(&environment_id, &submitted.task_id)
        .await
        .expect("reconnect");
    assert_eq!(task.task_id, submitted.task_id);
    assert_eq!(task.status, "accepted");
    assert_eq!(task.operation, orion_contracts::TaskOperation::Test);
    let conflict = other
        .submit_task(submit(&environment_id, &key, &["//app:lib"]))
        .await
        .expect_err("a build must not replay a test");
    assert_eq!(conflict.code(), orion_contracts::ErrorEnvelope::CONFLICT);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn submit_is_idempotent_on_replay() {
    let db = store().await;
    let environment_id = unique("env");
    let idempotency_key = unique("idem");
    let first = db
        .submit_task(submit(&environment_id, &idempotency_key, &["//app:lib"]))
        .await
        .expect("first");
    let second = db
        .submit_task(submit(&environment_id, &idempotency_key, &["//app:lib"]))
        .await
        .expect("replay");
    assert_eq!(first.task_id, second.task_id);
    assert_eq!(first.attempt_id, second.attempt_id);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn submit_conflicts_when_canonical_differs() {
    let db = store().await;
    let environment_id = unique("env");
    let idempotency_key = unique("idem");
    db.submit_task(submit(&environment_id, &idempotency_key, &["//app:lib"]))
        .await
        .expect("first");
    let err = db
        .submit_task(submit(&environment_id, &idempotency_key, &["//app:other"]))
        .await
        .expect_err("conflict");
    assert_eq!(err.code(), ErrorEnvelope::CONFLICT);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn duplicate_targets_are_first_seen_deduped_and_replay_hits() {
    let db = store().await;
    let environment_id = unique("env");
    let idempotency_key = unique("idem");
    let submitted = db
        .submit_task(submit(
            &environment_id,
            &idempotency_key,
            &["//pkg:a", "//pkg:a", "//pkg:b"],
        ))
        .await
        .expect("submit");
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM targets WHERE task_id = $1 AND environment_id = $2",
    )
    .bind(&submitted.task_id)
    .bind(&environment_id)
    .fetch_one(db.pool())
    .await
    .expect("targets");
    assert_eq!(count, 2);
    let task = db
        .get_task(&environment_id, &submitted.task_id)
        .await
        .expect("task");
    assert_eq!(
        task.request_targets,
        vec!["//pkg:a".to_owned(), "//pkg:b".to_owned()]
    );
    let replay = db
        .submit_task(submit(
            &environment_id,
            &idempotency_key,
            &["//pkg:a", "//pkg:a", "//pkg:b"],
        ))
        .await
        .expect("replay");
    assert_eq!(replay.task_id, submitted.task_id);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn same_key_different_canonical_order_conflicts() {
    let db = store().await;
    let environment_id = unique("env");
    let idempotency_key = unique("idem");
    db.submit_task(submit(
        &environment_id,
        &idempotency_key,
        &["//pkg:a", "//pkg:b"],
    ))
    .await
    .expect("first");
    let err = db
        .submit_task(submit(
            &environment_id,
            &idempotency_key,
            &["//pkg:b", "//pkg:a"],
        ))
        .await
        .expect_err("order conflict");
    assert_eq!(err.code(), ErrorEnvelope::CONFLICT);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn retry_from_failed_creates_new_attempt_and_updates_task() {
    let db = store().await;
    let environment_id = unique("env");
    let mut request = submit(&environment_id, &unique("idem"), &["//app:lib"]);
    request.operation = orion_contracts::TaskOperation::Test;
    let submitted = db.submit_task(request).await.expect("submit");
    sqlx::query(
        "UPDATE build_attempts SET status = 'failed', updated_at = created_at
         WHERE attempt_id = $1",
    )
    .bind(&submitted.attempt_id)
    .execute(db.pool())
    .await
    .expect("fail attempt");
    sqlx::query("UPDATE tasks SET status = 'failed' WHERE task_id = $1")
        .bind(&submitted.task_id)
        .execute(db.pool())
        .await
        .expect("fail task");
    let before = db
        .get_task(&environment_id, &submitted.task_id)
        .await
        .expect("before retry");
    db.clock().advance(TimeDelta::seconds(1));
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
    let old_status: String =
        sqlx::query_scalar("SELECT status FROM build_attempts WHERE attempt_id = $1")
            .bind(&submitted.attempt_id)
            .fetch_one(db.pool())
            .await
            .expect("old attempt");
    assert_eq!(old_status, "failed");
    let new_status: String =
        sqlx::query_scalar("SELECT status FROM build_attempts WHERE attempt_id = $1")
            .bind(&retried.attempt_id)
            .fetch_one(db.pool())
            .await
            .expect("new attempt");
    assert_eq!(new_status, "pending");
    let after = db
        .get_task(&environment_id, &submitted.task_id)
        .await
        .expect("after retry");
    assert_eq!(after.status, "accepted");
    assert!(after.updated_at > before.updated_at);
    assert_eq!(before.operation, orion_contracts::TaskOperation::Test);
    assert_eq!(after.operation, before.operation);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn get_latest_attempt_returns_the_highest_attempt_number() {
    let db = store().await;
    let environment_id = unique("env");
    let submitted = db
        .submit_task(submit(&environment_id, &unique("idem"), &["//app:lib"]))
        .await
        .expect("submit");
    sqlx::query("UPDATE build_attempts SET status = 'failed' WHERE attempt_id = $1")
        .bind(&submitted.attempt_id)
        .execute(db.pool())
        .await
        .expect("fail attempt");
    sqlx::query("UPDATE tasks SET status = 'failed' WHERE task_id = $1")
        .bind(&submitted.task_id)
        .execute(db.pool())
        .await
        .expect("fail task");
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

    let latest = db
        .get_latest_attempt(&environment_id, &submitted.task_id)
        .await
        .expect("latest attempt");
    assert_eq!(latest.attempt_id, retried.attempt_id);
    assert_eq!(latest.attempt_number, 2);
    assert_eq!(latest.task_id, submitted.task_id);
    assert_eq!(latest.environment_id, environment_id);
    assert_eq!(latest.status, "pending");
    assert_ne!(latest.attempt_id, submitted.attempt_id);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn retry_on_non_failed_conflicts() {
    let db = store().await;
    let environment_id = unique("env");
    let submitted = db
        .submit_task(submit(&environment_id, &unique("idem"), &["//app:lib"]))
        .await
        .expect("submit");
    let err = db
        .retry_task(RetryTask {
            environment_id: environment_id.clone(),
            task_id: submitted.task_id,
            idempotency_key: None,
            request_id: unique("req"),
            actor: unique("actor"),
        })
        .await
        .expect_err("pending retry");
    assert_eq!(err.code(), ErrorEnvelope::CONFLICT);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn get_task_is_environment_isolated() {
    let db = store().await;
    let env_a = unique("env");
    let env_b = unique("env");
    let submitted = db
        .submit_task(submit(&env_a, &unique("idem"), &["//app:lib"]))
        .await
        .expect("submit");
    let err = db
        .get_task(&env_b, &submitted.task_id)
        .await
        .expect_err("cross env");
    assert_eq!(err.code(), ErrorEnvelope::NOT_FOUND);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn illegal_target_is_rejected() {
    let db = store().await;
    let err = db
        .submit_task(submit(&unique("env"), &unique("idem"), &["../secret"]))
        .await
        .expect_err("illegal target");
    assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn more_than_max_unique_targets_is_invalid_request() {
    let db = store().await;
    let targets: Vec<String> = (0..257).map(|i| format!("//pkg:t{i}")).collect();
    let err = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: unique("env"),
            idempotency_key: unique("idem"),
            targets,
            source: None,
            request_id: unique("req"),
            actor: unique("actor"),
        })
        .await
        .expect_err("too many");
    assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn submit_in_txn_rollback_leaves_no_new_rows() {
    let db = store().await;
    let environment_id = unique("env");
    let mut txn = db.begin().await.expect("begin");
    let submitted = db
        .submit_task_in_txn(
            &mut txn,
            submit(&environment_id, &unique("idem"), &["//app:lib"]),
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

async fn pending_count(db: &OrionDb<FrozenClock, RandomIdGenerator>, environment_id: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM build_attempts WHERE environment_id = $1 AND status = 'pending'",
    )
    .bind(environment_id)
    .fetch_one(db.pool())
    .await
    .expect("pending count")
}

async fn fill_pending(
    db: &OrionDb<FrozenClock, RandomIdGenerator>,
    environment_id: &str,
    count: usize,
) {
    for _ in 0..count {
        db.submit_task(submit(environment_id, &unique("idem"), &["//app:lib"]))
            .await
            .expect("fill pending queue");
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn pending_cap_rejects_new_submit_but_allows_idempotent_replay() {
    let db = store().await;
    let environment_id = unique("env");
    let idempotency_key = unique("idem");
    let first = db
        .submit_task(submit(&environment_id, &idempotency_key, &["//app:lib"]))
        .await
        .expect("first task");
    fill_pending(&db, &environment_id, 99).await;
    assert_eq!(pending_count(&db, &environment_id).await, 100);

    let err = db
        .submit_task(submit(&environment_id, &unique("idem"), &["//app:other"]))
        .await
        .expect_err("queue cap");
    assert_eq!(err.code(), ErrorEnvelope::UNAVAILABLE);
    assert_eq!(err.error.message, "pending attempt queue is full");

    let replay = db
        .submit_task(submit(&environment_id, &idempotency_key, &["//app:lib"]))
        .await
        .expect("idempotent replay above cap");
    assert_eq!(replay.task_id, first.task_id);
    assert_eq!(replay.attempt_id, first.attempt_id);
    assert_eq!(pending_count(&db, &environment_id).await, 100);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn pending_cap_rejects_retry() {
    let db = store().await;
    let environment_id = unique("env");
    let submitted = db
        .submit_task(submit(&environment_id, &unique("idem"), &["//app:lib"]))
        .await
        .expect("task to retry");
    sqlx::query("UPDATE build_attempts SET status = 'failed' WHERE attempt_id = $1")
        .bind(&submitted.attempt_id)
        .execute(db.pool())
        .await
        .expect("fail attempt");
    sqlx::query("UPDATE tasks SET status = 'failed' WHERE task_id = $1")
        .bind(&submitted.task_id)
        .execute(db.pool())
        .await
        .expect("fail task");
    fill_pending(&db, &environment_id, 100).await;

    let err = db
        .retry_task(RetryTask {
            environment_id: environment_id.clone(),
            task_id: submitted.task_id,
            idempotency_key: None,
            request_id: unique("req"),
            actor: unique("actor"),
        })
        .await
        .expect_err("retry queue cap");
    assert_eq!(err.code(), ErrorEnvelope::UNAVAILABLE);
    assert_eq!(err.error.message, "pending attempt queue is full");
    assert_eq!(pending_count(&db, &environment_id).await, 100);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn retry_at_99_creates_hundredth_pending_attempt() {
    let db = store().await;
    let environment_id = unique("env");
    let submitted = db
        .submit_task(submit(&environment_id, &unique("idem"), &["//app:lib"]))
        .await
        .expect("task to retry");
    sqlx::query("UPDATE build_attempts SET status = 'failed' WHERE attempt_id = $1")
        .bind(&submitted.attempt_id)
        .execute(db.pool())
        .await
        .expect("fail attempt");
    sqlx::query("UPDATE tasks SET status = 'failed' WHERE task_id = $1")
        .bind(&submitted.task_id)
        .execute(db.pool())
        .await
        .expect("fail task");
    fill_pending(&db, &environment_id, 99).await;

    let retried = db
        .retry_task(RetryTask {
            environment_id: environment_id.clone(),
            task_id: submitted.task_id,
            idempotency_key: None,
            request_id: unique("req"),
            actor: unique("actor"),
        })
        .await
        .expect("retry below cap");
    assert_ne!(retried.attempt_id, submitted.attempt_id);
    assert_eq!(pending_count(&db, &environment_id).await, 100);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn concurrent_submits_at_99_do_not_exceed_pending_cap() {
    let db = store().await;
    let environment_id = unique("env");
    fill_pending(&db, &environment_id, 99).await;
    let mut blocker = db.begin().await.expect("begin lock transaction");
    sqlx::query("SELECT environment_id FROM environments WHERE environment_id = $1 FOR UPDATE")
        .bind(&environment_id)
        .fetch_optional(&mut *blocker)
        .await
        .expect("lock environment");

    let barrier = Arc::new(Barrier::new(3));
    let left_db = store().await;
    let right_db = store().await;
    let left_request = submit(&environment_id, &unique("idem"), &["//app:left"]);
    let right_request = submit(&environment_id, &unique("idem"), &["//app:right"]);
    let left_barrier = Arc::clone(&barrier);
    let right_barrier = Arc::clone(&barrier);
    let left = tokio::spawn(async move {
        left_barrier.wait().await;
        left_db.submit_task(left_request).await
    });
    let right = tokio::spawn(async move {
        right_barrier.wait().await;
        right_db.submit_task(right_request).await
    });
    barrier.wait().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!left.is_finished(), "left submit bypassed environment lock");
    assert!(
        !right.is_finished(),
        "right submit bypassed environment lock"
    );
    blocker.commit().await.expect("release environment lock");

    let mut succeeded = 0;
    let mut rejected = 0;
    for result in [
        left.await.expect("join left"),
        right.await.expect("join right"),
    ] {
        match result {
            Ok(_) => succeeded += 1,
            Err(err) => {
                assert_eq!(err.code(), ErrorEnvelope::UNAVAILABLE);
                assert_eq!(err.error.message, "pending attempt queue is full");
                rejected += 1;
            }
        }
    }
    assert_eq!(succeeded, 1);
    assert_eq!(rejected, 1);
    assert_eq!(pending_count(&db, &environment_id).await, 100);
}
