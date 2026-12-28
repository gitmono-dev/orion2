use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use orion_contracts::error::ErrorEnvelope;
use orion_contracts::sse::decode_sse_event;
use orion_contracts::{LogManifest, LogManifestObjectKey, LogObjectKey};
use orion_db::{
    Clock, CompleteAttempt, FrozenClock, OrionDb, RandomIdGenerator, RegisterSession, SubmitTask,
    connect, migrate,
};
use orion_logs::{
    AppendChunk, AwsS3Config, AwsS3Store, FinalizeLogs, LogService, ObjectStore, PutOutcome,
    RetryingStore,
};
use orion_test_support::{InfraSession, S3Connect};
use sqlx::PgPool;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, OnceCell};

static MIGRATED: OnceCell<()> = OnceCell::const_new();
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static TEST_LOCK: Mutex<()> = Mutex::const_new(());

struct Fixture {
    _guard: tokio::sync::MutexGuard<'static, ()>,
    session: InfraSession,
    logs: LogService<FrozenClock, RandomIdGenerator, RetryingStore<AwsS3Store>>,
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

fn aws_store(connect: &S3Connect) -> RetryingStore<AwsS3Store> {
    let aws = AwsS3Store::new(AwsS3Config {
        endpoint: connect.endpoint().to_owned(),
        bucket: connect.bucket().to_owned(),
        access_key_id: connect.access_key_id().to_owned(),
        secret: connect.secret().to_owned(),
    })
    .expect("aws store");
    RetryingStore::new(aws)
}

async fn store() -> Fixture {
    let guard = TEST_LOCK.lock().await;
    ensure_migrated().await;
    let session = InfraSession::from_env().expect("test infra must be ready");
    let connect = session.s3_connect().expect("s3 connect");
    let logs = LogService::new(make_db(open_pool(&session).await), aws_store(&connect));
    Fixture {
        _guard: guard,
        session,
        logs,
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

fn fixture_chunk() -> (u64, String) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../orion-contracts/fixtures/ws/output.success.json");
    let raw = std::fs::read_to_string(path).expect("fixture");
    let value: serde_json::Value = serde_json::from_str(&raw).expect("json");
    assert_eq!(value["type"], "output");
    let sequence = value["sequence"].as_u64().expect("sequence");
    let chunk = value["chunk"].as_str().expect("chunk").to_owned();
    (sequence, chunk)
}

fn assert_domain_key(key: &str) {
    assert!(
        key.starts_with("environment/"),
        "domain key must not use scratch prefix: {key}"
    );
    assert!(
        !key.contains("run/"),
        "key must not use run/ scratch prefix"
    );
}

async fn unauth_status(endpoint: &str, bucket: &str, key: &str) -> u16 {
    let host = endpoint
        .strip_prefix("http://")
        .expect("loopback http endpoint");
    let mut stream = TcpStream::connect(host).await.expect("tcp");
    let request =
        format!("GET /{bucket}/{key} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read");
    let text = String::from_utf8_lossy(&buf);
    text.split_whitespace()
        .nth(1)
        .expect("status")
        .parse::<u16>()
        .expect("status u16")
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn rustfs_roundtrip_fixture_finalize_purge_and_new_connection_get() {
    let fx = store().await;
    let logs = &fx.logs;
    let claimed = seed(logs).await;
    let now = logs.db().clock().now();
    let (fixture_seq, fixture_chunk) = fixture_chunk();
    assert_eq!(fixture_seq, 1);
    let first = logs
        .append_chunk(append(&claimed, 1, &fixture_chunk, now))
        .await
        .expect("fixture seq 1");
    assert_domain_key(&first.object_key);
    logs.append_chunk(append(&claimed, 2, "line-two", now))
        .await
        .expect("seq 2");
    let connect = fx.session.s3_connect().expect("s3 connect");
    let fresh = aws_store(&connect);
    let body1 = fresh.get(&first.object_key).await.expect("get 1");
    let event = decode_sse_event(&serde_json::from_slice(&body1).expect("json")).expect("sse");
    match event {
        orion_contracts::SseEvent::LogChunk { data, sequence, .. } => {
            assert_eq!(sequence, 1);
            assert_eq!(data, fixture_chunk);
        }
        other => panic!("unexpected {other:?}"),
    }
    let key2 = LogObjectKey {
        environment_id: claimed.environment_id.clone(),
        attempt_id: claimed.attempt_id.clone(),
        sequence: 2,
    }
    .to_key();
    assert_domain_key(&key2);
    let body2 = fresh.get(&key2).await.expect("get 2");
    assert!(!body2.is_empty());
    let finalized = logs
        .finalize_logs(FinalizeLogs {
            environment_id: claimed.environment_id.clone(),
            attempt_id: claimed.attempt_id.clone(),
            worker_id: claimed.worker_id.clone(),
            lease_id: claimed.lease_id.clone(),
            now,
        })
        .await
        .expect("finalize");
    assert_domain_key(&finalized.manifest_object_key);
    let manifest_body = fresh
        .get(&finalized.manifest_object_key)
        .await
        .expect("manifest");
    let manifest: LogManifest = serde_json::from_slice(&manifest_body).expect("manifest json");
    manifest.validate().expect("manifest");
    assert_eq!(manifest.last_sequence, 2);
    let cursor = logs
        .db()
        .get_log_cursor(&claimed.environment_id, &claimed.attempt_id)
        .await
        .expect("cursor");
    assert_eq!(cursor.status, "complete");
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
        .expect("complete after finalize");
    logs.purge_logs(&claimed.environment_id, &claimed.attempt_id)
        .await
        .expect("purge");
    let gone = fresh
        .get(&first.object_key)
        .await
        .expect_err("purged chunk");
    assert_eq!(gone.code(), ErrorEnvelope::NOT_FOUND);
    let manifest_key = LogManifestObjectKey {
        environment_id: claimed.environment_id.clone(),
        attempt_id: claimed.attempt_id.clone(),
    }
    .to_key();
    let gone_manifest = fresh.get(&manifest_key).await.expect_err("purged manifest");
    assert_eq!(gone_manifest.code(), ErrorEnvelope::NOT_FOUND);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn rustfs_unauthenticated_get_is_not_200() {
    let fx = store().await;
    let logs = &fx.logs;
    let claimed = seed(logs).await;
    let now = logs.db().clock().now();
    let appended = logs
        .append_chunk(append(&claimed, 1, "private", now))
        .await
        .expect("seq 1");
    let connect = fx.session.s3_connect().expect("s3 connect");
    let status = unauth_status(connect.endpoint(), connect.bucket(), &appended.object_key).await;
    assert_ne!(status, 200);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn complete_attempt_before_finalize_does_not_write_manifest() {
    let fx = store().await;
    let logs = &fx.logs;
    let claimed = seed(logs).await;
    let now = logs.db().clock().now();
    logs.append_chunk(append(&claimed, 1, "one", now))
        .await
        .expect("seq 1");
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
        .expect("complete before finalize");
    let key = LogManifestObjectKey {
        environment_id: claimed.environment_id.clone(),
        attempt_id: claimed.attempt_id.clone(),
    }
    .to_key();
    let err = logs.store().get(&key).await.expect_err("no manifest");
    assert_eq!(err.code(), ErrorEnvelope::NOT_FOUND);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn rustfs_head_object_distinguishes_missing_and_authentication_errors() {
    let fx = store().await;
    let key = format!("{}/head-present", fx.session.prefix());
    fx.logs
        .store()
        .put_if_absent(&key, b"head")
        .await
        .expect("seed head object");
    fx.logs.store().head_object(&key).await.expect("present");
    let missing = fx
        .logs
        .store()
        .head_object(&format!("{}/head-missing", fx.session.prefix()))
        .await
        .expect_err("missing");
    assert_eq!(missing.code(), ErrorEnvelope::NOT_FOUND);
    assert_eq!(missing.error.message, "object was not found");

    let connect = fx.session.s3_connect().expect("s3 connect");
    let invalid = AwsS3Store::new(AwsS3Config {
        endpoint: connect.endpoint().to_owned(),
        bucket: connect.bucket().to_owned(),
        access_key_id: "missing-user".to_owned(),
        secret: "not-a-valid-test-secret".to_owned(),
    })
    .expect("invalid credential fixture");
    let auth = invalid.head_object(&key).await.expect_err("invalid user");
    assert_eq!(auth.code(), ErrorEnvelope::INVALID_REQUEST);
    assert_eq!(auth.error.message, "http 403");
}

struct CorruptGet<S> {
    inner: S,
}

#[async_trait]
impl<S: ObjectStore> ObjectStore for CorruptGet<S> {
    async fn put_if_absent(&self, key: &str, body: &[u8]) -> orion_contracts::Result<PutOutcome> {
        self.inner.put_if_absent(key, body).await
    }

    async fn get(&self, key: &str) -> orion_contracts::Result<Vec<u8>> {
        if key.starts_with(".preflight/") {
            Ok(b"corrupted preflight body".to_vec())
        } else {
            self.inner.get(key).await
        }
    }

    async fn head_object(&self, key: &str) -> orion_contracts::Result<()> {
        self.inner.head_object(key).await
    }

    async fn delete(&self, key: &str) -> orion_contracts::Result<()> {
        self.inner.delete(key).await
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn rustfs_preflight_roundtrip_cleans_success_and_failure() {
    let fx = store().await;
    let connect = fx.session.s3_connect().expect("s3 connect");
    let store = aws_store(&connect);
    let success = format!("boot-{}-success", fx.session.run_id());
    orion_logs::s3::preflight_roundtrip(&store, &success)
        .await
        .expect("successful roundtrip");
    let success_key = orion_logs::s3::preflight_object_key(&success).expect("key");
    let cleaned = store
        .head_object(&success_key)
        .await
        .expect_err("success cleanup");
    assert_eq!(cleaned.code(), ErrorEnvelope::NOT_FOUND);

    let corrupt = CorruptGet { inner: store };
    let failed = format!("boot-{}-corrupt", fx.session.run_id());
    let err = orion_logs::s3::preflight_roundtrip(&corrupt, &failed)
        .await
        .expect_err("corrupted readback");
    assert_eq!(err.code(), ErrorEnvelope::UNAVAILABLE);
    let failed_key = orion_logs::s3::preflight_object_key(&failed).expect("key");
    let cleaned = corrupt
        .inner
        .head_object(&failed_key)
        .await
        .expect_err("failure cleanup");
    assert_eq!(cleaned.code(), ErrorEnvelope::NOT_FOUND);

    let store = aws_store(&connect);
    let existing = format!("boot-{}-existing", fx.session.run_id());
    let existing_key = orion_logs::s3::preflight_object_key(&existing).expect("key");
    store
        .put_if_absent(&existing_key, b"different boot")
        .await
        .expect("other boot object");
    orion_logs::s3::preflight_roundtrip(&store, &existing)
        .await
        .expect_err("existing object conflict");
    assert_eq!(
        store
            .get(&existing_key)
            .await
            .expect("other boot preserved"),
        b"different boot"
    );
    store.delete(&existing_key).await.expect("fixture cleanup");
}
