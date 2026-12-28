use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::{TimeZone, Utc};
use orion_contracts::sse::{SseEvent, encode_sse_event};
use orion_contracts::{ErrorEnvelope, ORION_V1_NAMESPACE, ORION_V1_SCHEMA_VERSION};
use orion_db::{
    Clock, FrozenClock, OrionDb, RandomIdGenerator, RegisterSession, SubmitTask, connect, migrate,
};
use orion_logs::{AppendChunk, FinalizeLogs, HUB_CAPACITY, LogHub, LogService, MemoryObjectStore};
use orion_test_support::InfraSession;
use sqlx::PgPool;
use tokio::sync::broadcast::error::RecvError;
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
    format!("pt05{prefix}{n:06}{nanos}")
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

fn chunk_event(environment_id: &str, attempt_id: &str, sequence: u64, data: &str) -> SseEvent {
    SseEvent::LogChunk {
        namespace: ORION_V1_NAMESPACE.to_owned(),
        version: ORION_V1_SCHEMA_VERSION,
        environment_id: environment_id.to_owned(),
        attempt_id: attempt_id.to_owned(),
        sequence,
        cursor: sequence.to_string(),
        data: data.to_owned(),
    }
}

#[tokio::test]
async fn lagged_subscriber_maps_to_unavailable() {
    let hub = LogHub::new();
    let mut rx = hub.subscribe("env1", "att1");
    for sequence in 1..=(HUB_CAPACITY as u64 + 1) {
        hub.publish(
            "env1",
            "att1",
            chunk_event("env1", "att1", sequence, "overflow"),
        );
    }
    match rx.recv().await {
        Err(err @ RecvError::Lagged(_)) => {
            let envelope = LogHub::lagged_is_unavailable(err);
            assert_eq!(envelope.code(), ErrorEnvelope::UNAVAILABLE);
        }
        other => panic!("expected lagged unavailable, got {other:?}"),
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn subscriber_receives_chunk_and_complete_after_append_and_finalize() {
    let fx = store().await;
    let logs = &fx.logs;
    let claimed = seed(logs).await;
    let now = logs.db().clock().now();
    let mut rx = logs
        .hub()
        .subscribe(&claimed.environment_id, &claimed.attempt_id);
    logs.append_chunk(append(&claimed, 1, "line-one", now))
        .await
        .expect("seq 1");
    let chunk = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("chunk recv")
        .expect("chunk event");
    match &chunk {
        SseEvent::LogChunk { sequence, data, .. } => {
            assert_eq!(*sequence, 1);
            assert_eq!(data, "line-one");
        }
        other => panic!("expected log.chunk, got {other:?}"),
    }
    let frame = encode_sse_event(&chunk);
    assert!(frame.contains("id: 1\n"));
    assert!(frame.contains("event: log.chunk\n"));
    assert!(frame.contains("data: {"));
    assert!(frame.ends_with("\n\n"));
    logs.finalize_logs(FinalizeLogs {
        environment_id: claimed.environment_id.clone(),
        attempt_id: claimed.attempt_id.clone(),
        worker_id: claimed.worker_id.clone(),
        lease_id: claimed.lease_id.clone(),
        now,
    })
    .await
    .expect("finalize");
    let complete = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("complete recv")
        .expect("complete event");
    match &complete {
        SseEvent::LogComplete {
            sequence, cursor, ..
        } => {
            assert_eq!(*sequence, 1);
            assert_eq!(cursor, "1");
        }
        other => panic!("expected log.complete, got {other:?}"),
    }
    let complete_frame = encode_sse_event(&complete);
    assert!(complete_frame.contains("event: log.complete\n"));
    assert!(complete_frame.contains("id: 1\n"));
}
