use std::time::{Duration, SystemTime, UNIX_EPOCH};

use orion_contracts::{ErrorEnvelope, LogManifest};
use orion_db::{
    ClaimResult, Clock, CompleteAttempt, OrionDb, RandomIdGenerator, RegisterSession, SubmitTask,
    SystemClock,
};
use orion_logs::{AppendChunk, FinalizeLogs, LogService, MemoryObjectStore, ObjectStore};
use orion_server::AppState;
use orion_test_support::InfraSession;
use sqlx::PgPool;

static TEST_LOCK: futures_util::lock::Mutex<()> = futures_util::lock::Mutex::new(());

type Db = OrionDb<SystemClock, RandomIdGenerator>;

struct Fixture {
    session: InfraSession,
    db: Db,
}

fn unique(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    format!("{prefix}-{nanos}")
}

async fn fixture() -> Fixture {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pool");
    orion_db::migrate(&pool).await.expect("migrate");
    let db = OrionDb::new(pool, SystemClock, RandomIdGenerator);
    Fixture { session, db }
}

async fn create_lease(db: &Db, environment_id: &str) -> ClaimResult {
    let seeded = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.to_owned(),
            idempotency_key: unique("idem-janitor"),
            targets: vec!["//app:server".to_owned()],
            source: None,
            request_id: unique("req-janitor"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("submit");
    db.register_session(RegisterSession {
        environment_id: environment_id.to_owned(),
        worker_id: "worker01".to_owned(),
        hostname: "worker-host01".to_owned(),
        credential_id: unique("cred-janitor"),
        request_id: unique("req-register"),
        actor: "service01".to_owned(),
    })
    .await
    .expect("register");
    let claim = db
        .claim_next_pending_attempt(environment_id, "worker01", SystemClock.now())
        .await
        .expect("claim")
        .expect("pending attempt");
    assert_eq!(claim.task_id, seeded.task_id);
    db.init_log_cursor(environment_id, &claim.attempt_id)
        .await
        .expect("pending log cursor");
    claim
}

async fn expire(db: &Db, lease_ids: &[String]) {
    sqlx::query(
        "UPDATE dispatch_leases SET expires_at = now() - interval '1 second'
         WHERE lease_id = ANY($1)",
    )
    .bind(lease_ids)
    .execute(db.pool())
    .await
    .expect("expire fixtures");
}

async fn app_state(fixture: &Fixture) -> AppState {
    let url = fixture
        .session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    AppState::connect(&url, fixture.session.jwt_hmac_secret())
        .await
        .expect("app state")
}

async fn start_server(fixture: &Fixture) -> tokio::task::JoinHandle<()> {
    let state = app_state(fixture).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    tokio::spawn(async move {
        orion_server::serve(listener, state).await.expect("serve");
    })
}

async fn lease_status(pool: &PgPool, lease_id: &str) -> String {
    sqlx::query_scalar("SELECT status FROM dispatch_leases WHERE lease_id = $1")
        .bind(lease_id)
        .fetch_one(pool)
        .await
        .expect("lease status")
}

async fn expired_count(pool: &PgPool, lease_ids: &[String]) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM dispatch_leases
         WHERE status = 'expired' AND lease_id = ANY($1)",
    )
    .bind(lease_ids)
    .fetch_one(pool)
    .await
    .expect("expired count")
}

async fn wait_expired(pool: &PgPool, lease_ids: &[String], expected: i64) {
    for _ in 0..100 {
        if expired_count(pool, lease_ids).await == expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "only {} leases expired",
        expired_count(pool, lease_ids).await
    );
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn janitor_requeues_pending_cursor_and_rejects_stale_complete() {
    let _guard = TEST_LOCK.lock().await;
    let fixture = fixture().await;
    let environment_id = unique("env-janitor-requeue");
    let claim = create_lease(&fixture.db, &environment_id).await;
    expire(&fixture.db, std::slice::from_ref(&claim.lease_id)).await;
    let server = start_server(&fixture).await;
    wait_expired(fixture.db.pool(), std::slice::from_ref(&claim.lease_id), 1).await;
    assert_eq!(
        lease_status(fixture.db.pool(), &claim.lease_id).await,
        "expired"
    );
    let attempt_status: String = sqlx::query_scalar(
        "SELECT status FROM build_attempts WHERE attempt_id = $1 AND environment_id = $2",
    )
    .bind(&claim.attempt_id)
    .bind(&environment_id)
    .fetch_one(fixture.db.pool())
    .await
    .expect("attempt status");
    assert_eq!(attempt_status, "pending");
    let task_status: String =
        sqlx::query_scalar("SELECT status FROM tasks WHERE task_id = $1 AND environment_id = $2")
            .bind(&claim.task_id)
            .bind(&environment_id)
            .fetch_one(fixture.db.pool())
            .await
            .expect("task status");
    assert_eq!(task_status, "accepted");
    let err = fixture
        .db
        .complete_attempt(CompleteAttempt {
            environment_id,
            worker_id: "worker01".to_owned(),
            lease_id: claim.lease_id,
            success: true,
            exit_code: Some(0),
            request_id: unique("req-stale-complete"),
            actor: "service01".to_owned(),
            now: SystemClock.now(),
        })
        .await
        .expect_err("stale complete");
    assert_eq!(err.code(), ErrorEnvelope::STALE_LEASE);
    server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn janitor_drains_101_leases_and_stops_with_server() {
    let _guard = TEST_LOCK.lock().await;
    let fixture = fixture().await;
    let mut lease_ids = Vec::new();
    for index in 0..101 {
        let environment_id = format!("env-janitor-batch-{index}-{}", unique("run"));
        let claim = create_lease(&fixture.db, &environment_id).await;
        lease_ids.push(claim.lease_id);
    }
    expire(&fixture.db, &lease_ids).await;
    let state = app_state(&fixture).await;
    orion_server::janitor_tick(&state)
        .await
        .expect("single tick");
    assert_eq!(expired_count(fixture.db.pool(), &lease_ids).await, 101);
    let readiness = create_lease(&fixture.db, &unique("env-janitor-ready")).await;
    expire(&fixture.db, std::slice::from_ref(&readiness.lease_id)).await;
    let server = start_server(&fixture).await;
    wait_expired(
        fixture.db.pool(),
        std::slice::from_ref(&readiness.lease_id),
        1,
    )
    .await;
    server.abort();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let claim = create_lease(&fixture.db, &unique("env-janitor-stopped")).await;
    expire(&fixture.db, std::slice::from_ref(&claim.lease_id)).await;
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    assert_eq!(
        lease_status(fixture.db.pool(), &claim.lease_id).await,
        "claimed"
    );
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn finalized_cursor_expires_failed_and_keeps_manifest() {
    let _guard = TEST_LOCK.lock().await;
    let fixture = fixture().await;
    let logs = LogService::new(
        OrionDb::new(fixture.db.pool().clone(), SystemClock, RandomIdGenerator),
        MemoryObjectStore::new(),
    );
    let environment_id = unique("env-janitor-finalized");
    let claim = create_lease(logs.db(), &environment_id).await;
    logs.append_chunk(AppendChunk {
        environment_id: environment_id.clone(),
        attempt_id: claim.attempt_id.clone(),
        worker_id: "worker01".to_owned(),
        lease_id: claim.lease_id.clone(),
        sequence: 1,
        chunk: "final chunk".to_owned(),
        now: SystemClock.now(),
    })
    .await
    .expect("append");
    let finalized = logs
        .finalize_logs(FinalizeLogs {
            environment_id: environment_id.clone(),
            attempt_id: claim.attempt_id.clone(),
            worker_id: "worker01".to_owned(),
            lease_id: claim.lease_id.clone(),
            now: SystemClock.now(),
        })
        .await
        .expect("finalize");
    expire(&fixture.db, std::slice::from_ref(&claim.lease_id)).await;
    let state = app_state(&fixture).await;
    orion_server::janitor_tick(&state)
        .await
        .expect("janitor tick");
    let attempt_status: String = sqlx::query_scalar(
        "SELECT status FROM build_attempts WHERE attempt_id = $1 AND environment_id = $2",
    )
    .bind(&claim.attempt_id)
    .bind(&environment_id)
    .fetch_one(fixture.db.pool())
    .await
    .expect("attempt status");
    assert_eq!(attempt_status, "failed");
    let task_status: String =
        sqlx::query_scalar("SELECT status FROM tasks WHERE task_id = $1 AND environment_id = $2")
            .bind(&claim.task_id)
            .bind(&environment_id)
            .fetch_one(fixture.db.pool())
            .await
            .expect("task status");
    assert_eq!(task_status, "failed");
    let body = logs
        .store()
        .get(&finalized.manifest_object_key)
        .await
        .expect("manifest remains");
    let manifest: LogManifest = serde_json::from_slice(&body).expect("manifest JSON");
    manifest.validate().expect("valid manifest");
    assert_eq!(manifest.last_sequence, 1);
}
