use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::{TimeZone, Utc};
use orion_contracts::error::ErrorEnvelope;
use orion_contracts::sse::SseEvent;
use orion_contracts::{LogObjectKey, ORION_V1_NAMESPACE, ORION_V1_SCHEMA_VERSION};
use orion_db::{
    Clock, FrozenClock, OrionDb, RandomIdGenerator, RegisterSession, SubmitTask, connect, migrate,
};
use orion_logs::{
    AppendChunk, LOG_READ_LIMIT_MAX, LogReadQuery, LogService, MemoryObjectStore, ObjectStore,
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
    attempt_id: String,
    lease_id: String,
}

fn unique(prefix: &str) -> String {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    format!("pt06{prefix}{n:06}{nanos}")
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

fn sequences(page: &orion_logs::LogPage) -> Vec<u64> {
    page.events
        .iter()
        .map(|event| match event {
            SseEvent::LogChunk { sequence, .. } | SseEvent::LogComplete { sequence, .. } => {
                *sequence
            }
        })
        .collect()
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn disconnect_resume_returns_seq2_without_duplicate_or_gap() {
    let fx = store().await;
    let logs = &fx.logs;
    let claimed = seed(logs).await;
    let now = logs.db().clock().now();
    let mut rx = logs
        .hub()
        .subscribe(&claimed.environment_id, &claimed.attempt_id);
    logs.append_chunk(append(&claimed, 1, "one", now))
        .await
        .expect("seq 1");
    let first = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("live recv")
        .expect("live event");
    match first {
        SseEvent::LogChunk { sequence, .. } => assert_eq!(sequence, 1),
        other => panic!("expected chunk, got {other:?}"),
    }
    drop(rx);
    logs.append_chunk(append(&claimed, 2, "two", now))
        .await
        .expect("seq 2");
    let page = logs
        .read_logs(
            &claimed.environment_id,
            &claimed.attempt_id,
            LogReadQuery {
                after_sequence: 1,
                limit: 50,
            },
        )
        .await
        .expect("resume");
    assert_eq!(sequences(&page), vec![2]);
    assert_eq!(page.committed, 2);
    assert_eq!(page.next_cursor, None);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn limit_page_sets_next_cursor_then_finishes() {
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
    logs.append_chunk(append(&claimed, 3, "three", now))
        .await
        .expect("seq 3");
    let first = logs
        .read_logs(
            &claimed.environment_id,
            &claimed.attempt_id,
            LogReadQuery {
                after_sequence: 0,
                limit: 2,
            },
        )
        .await
        .expect("page 1");
    assert_eq!(sequences(&first), vec![1, 2]);
    assert_eq!(first.next_cursor.as_deref(), Some("2"));
    assert_eq!(first.committed, 3);
    let rest = logs
        .read_logs(
            &claimed.environment_id,
            &claimed.attempt_id,
            LogReadQuery {
                after_sequence: 2,
                limit: 2,
            },
        )
        .await
        .expect("page 2");
    assert_eq!(sequences(&rest), vec![3]);
    assert_eq!(rest.next_cursor, None);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn illegal_limit_is_invalid_request() {
    let fx = store().await;
    let logs = &fx.logs;
    let claimed = seed(logs).await;
    for limit in [0_u32, LOG_READ_LIMIT_MAX + 1] {
        let err = logs
            .read_logs(
                &claimed.environment_id,
                &claimed.attempt_id,
                LogReadQuery {
                    after_sequence: 0,
                    limit,
                },
            )
            .await
            .expect_err("illegal limit");
        assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn read_logs_is_environment_isolated_and_skips_orphan_puts() {
    let fx = store().await;
    let logs = &fx.logs;
    let claimed = seed(logs).await;
    let other = seed(logs).await;
    let now = logs.db().clock().now();
    logs.append_chunk(append(&claimed, 1, "one", now))
        .await
        .expect("seq 1");
    let orphan = LogObjectKey {
        environment_id: claimed.environment_id.clone(),
        attempt_id: claimed.attempt_id.clone(),
        sequence: 2,
    };
    let orphan_event = SseEvent::LogChunk {
        namespace: ORION_V1_NAMESPACE.to_owned(),
        version: ORION_V1_SCHEMA_VERSION,
        environment_id: claimed.environment_id.clone(),
        attempt_id: claimed.attempt_id.clone(),
        sequence: 2,
        cursor: "2".to_owned(),
        data: "orphan".to_owned(),
    };
    logs.store()
        .put_if_absent(
            &orphan.to_key(),
            &serde_json::to_vec(&orphan_event).expect("orphan json"),
        )
        .await
        .expect("orphan put");
    let page = logs
        .read_logs(
            &claimed.environment_id,
            &claimed.attempt_id,
            LogReadQuery {
                after_sequence: 0,
                limit: 50,
            },
        )
        .await
        .expect("committed only");
    assert_eq!(sequences(&page), vec![1]);
    assert_eq!(page.committed, 1);
    let err = logs
        .read_logs(
            &other.environment_id,
            &claimed.attempt_id,
            LogReadQuery {
                after_sequence: 0,
                limit: 50,
            },
        )
        .await
        .expect_err("cross env");
    assert_eq!(err.code(), ErrorEnvelope::NOT_FOUND);
}
