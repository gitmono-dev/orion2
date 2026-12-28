use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use orion_contracts::{ErrorEnvelope, decode_sse_event};
use orion_db::{
    Clock, CompleteAttempt, FrozenClock, OrionDb, RandomIdGenerator, RegisterSession, SubmitTask,
    connect, migrate,
};
use orion_logs::{
    AppendChunk, FinalizeLogs, LogService, MAX_CHUNK_BYTES, MemoryObjectStore, ObjectStore,
    PutOutcome,
};
use orion_test_support::InfraSession;
use sqlx::PgPool;
use tokio::sync::{Mutex, OnceCell};

static MIGRATED: OnceCell<()> = OnceCell::const_new();
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static TEST_LOCK: Mutex<()> = Mutex::const_new(());

struct Fixture {
    _guard: tokio::sync::MutexGuard<'static, ()>,
    logs: LogService<FrozenClock, RandomIdGenerator, MemoryObjectStore>,
}

struct Claimed {
    environment_id: String,
    worker_id: String,
    task_id: String,
    attempt_id: String,
    lease_id: String,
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
        logs: LogService::new(make_db(open_pool(&session).await), MemoryObjectStore::new()),
    }
}

async fn seed<S>(logs: &LogService<FrozenClock, RandomIdGenerator, S>) -> Claimed {
    let db = logs.db();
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
    let claim = db
        .claim_next_pending_attempt(&environment_id, &worker_id, db.clock().now())
        .await
        .expect("claim")
        .expect("work");
    db.init_log_cursor(&environment_id, &claim.attempt_id)
        .await
        .expect("init");
    Claimed {
        environment_id,
        worker_id,
        task_id: claim.task_id,
        attempt_id: submitted.attempt_id,
        lease_id: claim.lease_id,
    }
}

fn append(
    claimed: &Claimed,
    sequence: u64,
    chunk: &str,
    now: chrono::DateTime<Utc>,
) -> AppendChunk {
    AppendChunk {
        environment_id: claimed.environment_id.clone(),
        attempt_id: claimed.attempt_id.clone(),
        worker_id: claimed.worker_id.clone(),
        lease_id: claimed.lease_id.clone(),
        sequence,
        chunk: chunk.to_owned(),
        now,
    }
}

struct CrashAfterCreate {
    inner: std::sync::Arc<MemoryObjectStore>,
    fail_once: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait]
impl ObjectStore for CrashAfterCreate {
    async fn put_if_absent(&self, key: &str, body: &[u8]) -> orion_contracts::Result<PutOutcome> {
        let outcome = self.inner.put_if_absent(key, body).await?;
        if matches!(outcome, PutOutcome::Created)
            && self
                .fail_once
                .compare_exchange(true, false, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::UNAVAILABLE,
                "injected failure after Created put",
            ));
        }
        Ok(outcome)
    }

    async fn get(&self, key: &str) -> orion_contracts::Result<Vec<u8>> {
        self.inner.get(key).await
    }

    async fn head_object(&self, key: &str) -> orion_contracts::Result<()> {
        self.inner.head_object(key).await
    }

    async fn delete(&self, key: &str) -> orion_contracts::Result<()> {
        self.inner.delete(key).await
    }
}

struct DelayStore {
    inner: MemoryObjectStore,
    delay: Duration,
}

#[async_trait]
impl ObjectStore for DelayStore {
    async fn put_if_absent(&self, key: &str, body: &[u8]) -> orion_contracts::Result<PutOutcome> {
        tokio::time::sleep(self.delay).await;
        self.inner.put_if_absent(key, body).await
    }

    async fn get(&self, key: &str) -> orion_contracts::Result<Vec<u8>> {
        self.inner.get(key).await
    }

    async fn head_object(&self, key: &str) -> orion_contracts::Result<()> {
        tokio::time::sleep(self.delay).await;
        self.inner.head_object(key).await
    }

    async fn delete(&self, key: &str) -> orion_contracts::Result<()> {
        self.inner.delete(key).await
    }
}

#[tokio::test]
async fn prd04_head_object_timeout_is_bounded() {
    let store = orion_logs::RetryingStore::with_timeout(
        DelayStore {
            inner: MemoryObjectStore::new(),
            delay: Duration::from_millis(50),
        },
        Duration::from_millis(5),
    );
    let started = tokio::time::Instant::now();
    let err = store.head_object("delayed").await.expect_err("timeout");
    assert_eq!(err.code(), ErrorEnvelope::UNAVAILABLE);
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn append_seq_one_then_two_and_replay() {
    let fx = store().await;
    let logs = &fx.logs;
    let claimed = seed(logs).await;
    let now = logs.db().clock().now();
    let first = logs
        .append_chunk(append(&claimed, 1, "line-one", now))
        .await
        .expect("seq 1");
    assert_eq!(first.sequence, 1);
    assert_eq!(first.cursor, "1");
    let second = logs
        .append_chunk(append(&claimed, 2, "line-two", now))
        .await
        .expect("seq 2");
    assert_eq!(second.sequence, 2);
    let replay = logs
        .append_chunk(append(&claimed, 2, "line-two", now))
        .await
        .expect("replay");
    assert_eq!(replay.object_key, second.object_key);
    let body = logs.store().get(&first.object_key).await.expect("get");
    let event = decode_sse_event(&serde_json::from_slice(&body).expect("json")).expect("sse");
    match event {
        orion_contracts::SseEvent::LogChunk { data, sequence, .. } => {
            assert_eq!(sequence, 1);
            assert_eq!(data, "line-one");
        }
        other => panic!("unexpected {other:?}"),
    }
    let cursor = logs
        .db()
        .get_log_cursor(&claimed.environment_id, &claimed.attempt_id)
        .await
        .expect("cursor");
    assert_eq!(cursor.latest_committed_sequence, 2);
    assert_eq!(cursor.status, "writing");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn exists_different_body_is_conflict_and_stale_lease_is_rejected() {
    let fx = store().await;
    let logs = &fx.logs;
    let claimed = seed(logs).await;
    let now = logs.db().clock().now();
    let first = logs
        .append_chunk(append(&claimed, 1, "original", now))
        .await
        .expect("seq 1");
    let seq2_key = first.object_key.replace("/1.json", "/2.json");
    logs.store()
        .put_if_absent(&seq2_key, b"{\"not\":\"chunk\"}")
        .await
        .expect("wrong body");
    let err = logs
        .append_chunk(append(&claimed, 2, "line-two", now))
        .await
        .expect_err("exists mismatch");
    assert_eq!(err.code(), ErrorEnvelope::CONFLICT);

    let stale = logs
        .append_chunk(AppendChunk {
            lease_id: unique("lease"),
            ..append(&claimed, 2, "line-two", now)
        })
        .await
        .expect_err("stale");
    assert_eq!(stale.code(), ErrorEnvelope::STALE_LEASE);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn put_then_rollback_retry_advances_on_exists() {
    let guard = TEST_LOCK.lock().await;
    ensure_migrated().await;
    let session = InfraSession::from_env().expect("infra");
    let objects = std::sync::Arc::new(MemoryObjectStore::new());
    let fail_once = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let logs = LogService::new(
        make_db(open_pool(&session).await),
        CrashAfterCreate {
            inner: std::sync::Arc::clone(&objects),
            fail_once: std::sync::Arc::clone(&fail_once),
        },
    );
    let claimed = seed(&logs).await;
    let now = logs.db().clock().now();
    let prepared = append(&claimed, 1, "orphan-then-retry", now);
    let err = logs
        .append_chunk(prepared.clone())
        .await
        .expect_err("put created then fail");
    assert_eq!(err.code(), ErrorEnvelope::UNAVAILABLE);
    let cursor = logs
        .db()
        .get_log_cursor(&claimed.environment_id, &claimed.attempt_id)
        .await
        .expect("cursor after rollback");
    assert_eq!(cursor.latest_committed_sequence, 0);
    assert_eq!(cursor.status, "pending");
    let retry = LogService::new(
        make_db(open_pool(&session).await),
        CrashAfterCreate {
            inner: objects,
            fail_once,
        },
    );
    let advanced = retry
        .append_chunk(prepared)
        .await
        .expect("exists then advance");
    assert_eq!(advanced.sequence, 1);
    let cursor = retry
        .db()
        .get_log_cursor(&claimed.environment_id, &claimed.attempt_id)
        .await
        .expect("cursor");
    assert_eq!(cursor.latest_committed_sequence, 1);
    drop(guard);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn gap_backtrack_empty_and_too_large_are_invalid() {
    let fx = store().await;
    let logs = &fx.logs;
    let claimed = seed(logs).await;
    let now = logs.db().clock().now();
    let gap = logs
        .append_chunk(append(&claimed, 2, "gap", now))
        .await
        .expect_err("gap");
    assert_eq!(gap.code(), ErrorEnvelope::INVALID_REQUEST);
    logs.append_chunk(append(&claimed, 1, "ok", now))
        .await
        .expect("seq 1");
    let back = logs
        .append_chunk(append(&claimed, 0, "zero", now))
        .await
        .expect_err("zero");
    assert_eq!(back.code(), ErrorEnvelope::INVALID_REQUEST);
    let empty = logs
        .append_chunk(append(&claimed, 2, "", now))
        .await
        .expect_err("empty");
    assert_eq!(empty.code(), ErrorEnvelope::INVALID_REQUEST);
    let too_large = logs
        .append_chunk(append(&claimed, 2, &"x".repeat(MAX_CHUNK_BYTES + 1), now))
        .await
        .expect_err("too large");
    assert_eq!(too_large.code(), ErrorEnvelope::INVALID_REQUEST);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn append_is_environment_isolated() {
    let fx = store().await;
    let logs = &fx.logs;
    let claimed = seed(logs).await;
    let now = logs.db().clock().now();
    let err = logs
        .append_chunk(AppendChunk {
            environment_id: unique("env"),
            ..append(&claimed, 1, "x", now)
        })
        .await
        .expect_err("cross env");
    assert!(
        err.code() == ErrorEnvelope::NOT_FOUND || err.code() == ErrorEnvelope::STALE_LEASE,
        "{}",
        err.code()
    );
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn finalize_writes_manifest_without_completing_the_attempt() {
    let fx = store().await;
    let logs = &fx.logs;
    let claimed = seed(logs).await;
    let now = logs.db().clock().now();
    logs.append_chunk(append(&claimed, 1, "one", now))
        .await
        .expect("seq 1");
    logs.append_chunk(append(&claimed, 2, "two", now))
        .await
        .expect("seq 2");
    let result = logs
        .finalize_logs(FinalizeLogs {
            environment_id: claimed.environment_id.clone(),
            attempt_id: claimed.attempt_id.clone(),
            worker_id: claimed.worker_id.clone(),
            lease_id: claimed.lease_id.clone(),
            now,
        })
        .await
        .expect("finalize");
    assert_eq!(result.last_sequence, 2);
    let body = logs
        .store()
        .get(&result.manifest_object_key)
        .await
        .expect("manifest");
    let manifest: orion_contracts::LogManifest =
        serde_json::from_slice(&body).expect("manifest json");
    manifest.validate().expect("validate");
    assert_eq!(manifest.last_sequence, 2);
    let cursor = logs
        .db()
        .get_log_cursor(&claimed.environment_id, &claimed.attempt_id)
        .await
        .expect("cursor");
    assert_eq!(cursor.latest_committed_sequence, 2);
    assert_eq!(cursor.status, "complete");
    assert_eq!(
        cursor.manifest_object_key.as_deref(),
        Some(result.manifest_object_key.as_str())
    );
    let task = logs
        .db()
        .get_task(&claimed.environment_id, &claimed.task_id)
        .await
        .expect("task");
    assert_eq!(task.status, "running");
    let after = logs
        .append_chunk(append(&claimed, 3, "after-finalize", now))
        .await
        .expect_err("append after finalize");
    assert_eq!(after.code(), ErrorEnvelope::INVALID_REQUEST);
    logs.db()
        .complete_attempt(CompleteAttempt {
            environment_id: claimed.environment_id.clone(),
            worker_id: claimed.worker_id.clone(),
            lease_id: claimed.lease_id.clone(),
            success: true,
            exit_code: Some(0),
            request_id: unique("req"),
            actor: unique("actor"),
            now,
        })
        .await
        .expect("complete still works");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn concurrent_append_and_finalize_keep_manifest_aligned_with_cursor() {
    let guard = TEST_LOCK.lock().await;
    ensure_migrated().await;
    let session = InfraSession::from_env().expect("infra");
    let delay = DelayStore {
        inner: MemoryObjectStore::new(),
        delay: Duration::from_millis(50),
    };
    let logs = Arc::new(LogService::new(make_db(open_pool(&session).await), delay));
    let claimed = seed(&logs).await;
    let now = logs.db().clock().now();
    logs.append_chunk(append(&claimed, 1, "one", now))
        .await
        .expect("seq 1");
    let append_logs = Arc::clone(&logs);
    let finalize_logs = Arc::clone(&logs);
    let claimed_append = Claimed {
        environment_id: claimed.environment_id.clone(),
        worker_id: claimed.worker_id.clone(),
        task_id: claimed.task_id.clone(),
        attempt_id: claimed.attempt_id.clone(),
        lease_id: claimed.lease_id.clone(),
    };
    let claimed_finalize = Claimed {
        environment_id: claimed.environment_id.clone(),
        worker_id: claimed.worker_id.clone(),
        task_id: claimed.task_id.clone(),
        attempt_id: claimed.attempt_id.clone(),
        lease_id: claimed.lease_id.clone(),
    };
    let append_join = tokio::spawn(async move {
        append_logs
            .append_chunk(append(&claimed_append, 2, "two", now))
            .await
    });
    let finalize_join = tokio::spawn(async move {
        finalize_logs
            .finalize_logs(FinalizeLogs {
                environment_id: claimed_finalize.environment_id,
                attempt_id: claimed_finalize.attempt_id,
                worker_id: claimed_finalize.worker_id,
                lease_id: claimed_finalize.lease_id,
                now,
            })
            .await
    });
    let append_result = append_join.await.expect("append join");
    let finalize_result = finalize_join.await.expect("finalize join");
    let cursor = logs
        .db()
        .get_log_cursor(&claimed.environment_id, &claimed.attempt_id)
        .await
        .expect("cursor");
    let key = orion_contracts::LogManifestObjectKey {
        environment_id: claimed.environment_id.clone(),
        attempt_id: claimed.attempt_id.clone(),
    }
    .to_key();
    match (append_result, finalize_result) {
        (Ok(_), Ok(fin)) => {
            assert_eq!(cursor.latest_committed_sequence, 2);
            assert_eq!(fin.last_sequence, 2);
            let body = logs.store().inner.get(&key).await.expect("manifest");
            let manifest: orion_contracts::LogManifest =
                serde_json::from_slice(&body).expect("json");
            assert_eq!(manifest.last_sequence, 2);
        }
        (Err(append_err), Ok(fin)) => {
            assert!(
                append_err.code() == ErrorEnvelope::INVALID_REQUEST
                    || append_err.code() == ErrorEnvelope::STALE_LEASE,
                "{}",
                append_err.code()
            );
            assert_eq!(cursor.latest_committed_sequence, 1);
            assert_eq!(fin.last_sequence, 1);
            let body = logs.store().inner.get(&key).await.expect("manifest");
            let manifest: orion_contracts::LogManifest =
                serde_json::from_slice(&body).expect("json");
            assert_eq!(manifest.last_sequence, 1);
        }
        other => panic!("illegal concurrent outcome: {other:?}"),
    }
    drop(guard);
}
