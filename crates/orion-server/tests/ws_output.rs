use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use orion_contracts::{
    JwtClaims, LogManifestObjectKey, LogObjectKey, SERVER_RUNNER_JWT_POLICY, SseEvent, WsMessage,
};
use orion_db::{ClaimResult, LogCursorRecord};
use orion_logs::{AwsS3Config, AwsS3Store, ObjectStore, RetryingStore};
use orion_server::AppState;
use orion_test_support::{InfraSession, S3Connect, encode_test_jwt};
use sqlx::PgPool;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type Client = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
type TestStore = RetryingStore<AwsS3Store>;

static TEST_LOCK: futures_util::lock::Mutex<()> = futures_util::lock::Mutex::new(());

struct Worker {
    pool: PgPool,
    server: tokio::task::JoinHandle<()>,
    socket: Client,
    store: TestStore,
    environment_id: String,
    claim: ClaimResult,
}

fn unique() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_nanos()
        .to_string()
}

fn aws_config(connect: &S3Connect) -> AwsS3Config {
    AwsS3Config {
        endpoint: connect.endpoint().to_owned(),
        bucket: connect.bucket().to_owned(),
        access_key_id: connect.access_key_id().to_owned(),
        secret: connect.secret().to_owned(),
    }
}

async fn pool(session: &InfraSession) -> PgPool {
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pool");
    orion_db::migrate(&pool).await.expect("migrate");
    pool
}

fn cursor_db(
    pool: &PgPool,
) -> orion_db::OrionDb<orion_db::SystemClock, orion_db::RandomIdGenerator> {
    orion_db::OrionDb::new(
        pool.clone(),
        orion_db::SystemClock,
        orion_db::RandomIdGenerator,
    )
}

async fn dispatched_worker() -> Worker {
    let session = InfraSession::from_env().expect("test infra");
    let pool = pool(&session).await;
    let environment_id = format!("env-output-{}", unique());
    let seeded = cursor_db(&pool)
        .submit_task(orion_db::SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.clone(),
            idempotency_key: format!("idem-output-{}", unique()),
            targets: vec!["//app:server".to_owned()],
            source: None,
            request_id: format!("req-output-{}", unique()),
            actor: "service01".to_owned(),
        })
        .await
        .expect("seed task");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_secs() as i64;
    let claims = JwtClaims {
        iss: SERVER_RUNNER_JWT_POLICY.iss.to_owned(),
        aud: vec![SERVER_RUNNER_JWT_POLICY.aud.to_owned()],
        sub: "worker01".to_owned(),
        environment_id: environment_id.clone(),
        scope: "runner.connect".to_owned(),
        exp: now + 60,
        nbf: now,
        jti: format!("jti-output-{}", unique()),
    };
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let connect = session.s3_connect().expect("s3 connect");
    let state = AppState::connect(&url, session.jwt_hmac_secret())
        .await
        .expect("app state")
        .with_log_store(aws_config(&connect))
        .expect("log store");
    let store = RetryingStore::new(AwsS3Store::new(aws_config(&connect)).expect("test store"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let address = listener.local_addr().expect("address");
    let server = tokio::spawn(async move {
        orion_server::serve(listener, state).await.expect("serve");
    });
    let mut request = format!("ws://{address}/v1/workers")
        .into_client_request()
        .expect("request");
    request.headers_mut().insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {token}")).expect("authorization"),
    );
    request
        .headers_mut()
        .insert("x-request-id", HeaderValue::from_static("req-ws-output"));
    let (mut socket, _) = tokio_tungstenite::connect_async(request)
        .await
        .expect("websocket");
    let register = WsMessage::Register {
        namespace: "orion.v1".to_owned(),
        version: 1,
        worker_id: "worker01".to_owned(),
        hostname: "worker-host01".to_owned(),
        environment_id: environment_id.clone(),
    };
    socket
        .send(Message::Text(
            serde_json::to_string(&register).expect("register").into(),
        ))
        .await
        .expect("register");
    let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .expect("task timeout")
        .expect("connection")
        .expect("task frame");
    let Message::Text(text) = message else {
        panic!("expected task");
    };
    let value = serde_json::from_str(&text).expect("task JSON");
    let Ok(WsMessage::Task {
        task_id,
        attempt_id,
        lease_id,
        worker_id,
        environment_id: task_environment,
        ..
    }) = orion_contracts::decode_ws_message(&value)
    else {
        panic!("expected task, got {text}");
    };
    assert_eq!(task_id, seeded.task_id);
    assert_eq!(attempt_id, seeded.attempt_id);
    assert_eq!(worker_id, "worker01");
    assert_eq!(task_environment, environment_id);
    let claim = ClaimResult {
        task_id,
        attempt_id,
        lease_id,
    };
    Worker {
        pool,
        server,
        socket,
        store,
        environment_id,
        claim,
    }
}

async fn output(socket: &mut Client, claim: &ClaimResult, sequence: u64, chunk: &str) {
    let message = WsMessage::Output {
        namespace: "orion.v1".to_owned(),
        version: 1,
        worker_id: "worker01".to_owned(),
        task_id: claim.task_id.clone(),
        attempt_id: claim.attempt_id.clone(),
        lease_id: claim.lease_id.clone(),
        sequence,
        chunk: chunk.to_owned(),
    };
    socket
        .send(Message::Text(
            serde_json::to_string(&message).expect("output").into(),
        ))
        .await
        .expect("send output");
}

async fn complete(socket: &mut Client, claim: &ClaimResult, success: bool, exit_code: i32) {
    let message = WsMessage::Complete {
        namespace: "orion.v1".to_owned(),
        version: 1,
        worker_id: "worker01".to_owned(),
        task_id: claim.task_id.clone(),
        attempt_id: claim.attempt_id.clone(),
        lease_id: claim.lease_id.clone(),
        success,
        exit_code: Some(exit_code),
    };
    socket
        .send(Message::Text(
            serde_json::to_string(&message).expect("complete").into(),
        ))
        .await
        .expect("send complete");
}

async fn response(socket: &mut Client) -> Message {
    tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .expect("response timeout")
        .expect("connection")
        .expect("response")
}

async fn cursor(worker: &Worker) -> LogCursorRecord {
    cursor_db(&worker.pool)
        .get_log_cursor(&worker.environment_id, &worker.claim.attempt_id)
        .await
        .expect("cursor")
}

async fn attempt_status(pool: &PgPool, attempt_id: &str) -> String {
    sqlx::query_scalar("SELECT status FROM build_attempts WHERE attempt_id = $1")
        .bind(attempt_id)
        .fetch_one(pool)
        .await
        .expect("attempt status")
}

async fn wait_attempt_status(pool: &PgPool, attempt_id: &str, expected: &str) {
    for _ in 0..60 {
        if attempt_status(pool, attempt_id).await == expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("attempt did not become {expected}");
}

async fn wait_sequence(worker: &Worker, sequence: i64) {
    for _ in 0..60 {
        if let Ok(record) = cursor_db(&worker.pool)
            .get_log_cursor(&worker.environment_id, &worker.claim.attempt_id)
            .await
            && record.latest_committed_sequence == sequence
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("log sequence did not become {sequence}");
}

fn chunk_key(worker: &Worker, sequence: u64) -> String {
    LogObjectKey {
        environment_id: worker.environment_id.clone(),
        attempt_id: worker.claim.attempt_id.clone(),
        sequence,
    }
    .to_key()
}

fn manifest_key(worker: &Worker) -> String {
    LogManifestObjectKey {
        environment_id: worker.environment_id.clone(),
        attempt_id: worker.claim.attempt_id.clone(),
    }
    .to_key()
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn output_is_stored_before_successful_complete() {
    let _guard = TEST_LOCK.lock().await;
    let mut worker = dispatched_worker().await;
    sqlx::query("DELETE FROM build_log_cursors WHERE attempt_id = $1")
        .bind(&worker.claim.attempt_id)
        .execute(&worker.pool)
        .await
        .expect("remove cursor to test initialization");
    output(&mut worker.socket, &worker.claim, 1, "hello").await;
    wait_sequence(&worker, 1).await;
    let body = worker
        .store
        .get(&chunk_key(&worker, 1))
        .await
        .expect("chunk");
    let event: SseEvent = serde_json::from_slice(&body).expect("chunk event");
    assert!(matches!(event, SseEvent::LogChunk { ref data, .. } if data == "hello"));
    complete(&mut worker.socket, &worker.claim, true, 0).await;
    wait_attempt_status(&worker.pool, &worker.claim.attempt_id, "succeeded").await;
    let cursor = cursor(&worker).await;
    assert_eq!(cursor.status, "complete");
    let manifest_key = manifest_key(&worker);
    assert_eq!(
        cursor.manifest_object_key.as_deref(),
        Some(manifest_key.as_str())
    );
    let manifest: orion_contracts::LogManifest =
        serde_json::from_slice(&worker.store.get(&manifest_key).await.expect("manifest"))
            .expect("manifest JSON");
    assert_eq!(manifest.last_sequence, 1);
    worker.server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn output_allows_failed_complete() {
    let _guard = TEST_LOCK.lock().await;
    let mut worker = dispatched_worker().await;
    output(&mut worker.socket, &worker.claim, 1, "failure").await;
    wait_sequence(&worker, 1).await;
    complete(&mut worker.socket, &worker.claim, false, 1).await;
    wait_attempt_status(&worker.pool, &worker.claim.attempt_id, "failed").await;
    assert_eq!(cursor(&worker).await.status, "complete");
    worker.server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn empty_log_cannot_complete_either_way() {
    let _guard = TEST_LOCK.lock().await;
    let mut worker = dispatched_worker().await;
    for success in [true, false] {
        complete(
            &mut worker.socket,
            &worker.claim,
            success,
            i32::from(!success),
        )
        .await;
        assert_eq!(
            response(&mut worker.socket).await,
            Message::Text("invalid_request".to_owned().into())
        );
        assert_eq!(
            attempt_status(&worker.pool, &worker.claim.attempt_id).await,
            "leased"
        );
        assert_eq!(cursor(&worker).await.status, "pending");
    }
    worker.server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn expired_output_is_stale_without_new_object() {
    let _guard = TEST_LOCK.lock().await;
    let mut worker = dispatched_worker().await;
    output(&mut worker.socket, &worker.claim, 1, "one").await;
    wait_sequence(&worker, 1).await;
    sqlx::query(
        "UPDATE dispatch_leases SET expires_at = NOW() - INTERVAL '1 second'
         WHERE lease_id = $1",
    )
    .bind(&worker.claim.lease_id)
    .execute(&worker.pool)
    .await
    .expect("expire lease");
    output(&mut worker.socket, &worker.claim, 2, "two").await;
    assert_eq!(
        response(&mut worker.socket).await,
        Message::Text("stale_lease".to_owned().into())
    );
    let error = worker
        .store
        .get(&chunk_key(&worker, 2))
        .await
        .expect_err("no expired chunk");
    assert_eq!(error.code(), orion_contracts::ErrorEnvelope::NOT_FOUND);
    assert_eq!(cursor(&worker).await.latest_committed_sequence, 1);
    worker.server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn expired_complete_is_stale_without_changing_attempt_or_cursor() {
    let _guard = TEST_LOCK.lock().await;
    let mut worker = dispatched_worker().await;
    output(&mut worker.socket, &worker.claim, 1, "one").await;
    wait_sequence(&worker, 1).await;
    let before = cursor(&worker).await;
    sqlx::query(
        "UPDATE dispatch_leases SET expires_at = NOW() - INTERVAL '1 second'
         WHERE lease_id = $1",
    )
    .bind(&worker.claim.lease_id)
    .execute(&worker.pool)
    .await
    .expect("expire lease");
    complete(&mut worker.socket, &worker.claim, true, 0).await;
    assert_eq!(
        response(&mut worker.socket).await,
        Message::Text("stale_lease".to_owned().into())
    );
    assert_eq!(
        attempt_status(&worker.pool, &worker.claim.attempt_id).await,
        "leased"
    );
    let after = cursor(&worker).await;
    assert_eq!(after.status, before.status);
    assert_eq!(after.manifest_object_key, before.manifest_object_key);
    worker.server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn close_disconnects_session_without_changing_lease() {
    let _guard = TEST_LOCK.lock().await;
    let mut worker = dispatched_worker().await;
    let lease_before: String =
        sqlx::query_scalar("SELECT status FROM dispatch_leases WHERE lease_id = $1")
            .bind(&worker.claim.lease_id)
            .fetch_one(&worker.pool)
            .await
            .expect("lease before close");
    worker.socket.close(None).await.expect("close websocket");
    let mut session = String::new();
    for _ in 0..60 {
        session = sqlx::query_scalar(
            "SELECT status FROM worker_sessions
             WHERE environment_id = $1 AND worker_id = 'worker01'",
        )
        .bind(&worker.environment_id)
        .fetch_one(&worker.pool)
        .await
        .expect("session status");
        if session == "disconnected" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(session, "disconnected");
    let lease_after: String =
        sqlx::query_scalar("SELECT status FROM dispatch_leases WHERE lease_id = $1")
            .bind(&worker.claim.lease_id)
            .fetch_one(&worker.pool)
            .await
            .expect("lease after close");
    assert_eq!(lease_after, lease_before);
    worker.server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn mismatched_output_identifiers_do_not_store_chunks() {
    let _guard = TEST_LOCK.lock().await;
    let mut worker = dispatched_worker().await;
    output(&mut worker.socket, &worker.claim, 1, "one").await;
    wait_sequence(&worker, 1).await;
    for field in ["task_id", "attempt_id", "worker_id", "lease_id"] {
        let mut message = WsMessage::Output {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: "worker01".to_owned(),
            task_id: worker.claim.task_id.clone(),
            attempt_id: worker.claim.attempt_id.clone(),
            lease_id: worker.claim.lease_id.clone(),
            sequence: 2,
            chunk: "two".to_owned(),
        };
        match &mut message {
            WsMessage::Output {
                worker_id,
                task_id,
                attempt_id,
                lease_id,
                ..
            } => match field {
                "task_id" => *task_id = "task-other01".to_owned(),
                "attempt_id" => *attempt_id = "att-other01".to_owned(),
                "worker_id" => *worker_id = "worker02".to_owned(),
                "lease_id" => *lease_id = "lease-other01".to_owned(),
                _ => unreachable!(),
            },
            _ => unreachable!(),
        }
        worker
            .socket
            .send(Message::Text(
                serde_json::to_string(&message).expect("output").into(),
            ))
            .await
            .expect("send mismatched output");
        assert_eq!(
            response(&mut worker.socket).await,
            Message::Text("stale_lease".to_owned().into()),
            "{field}"
        );
        let error = worker
            .store
            .get(&chunk_key(&worker, 2))
            .await
            .expect_err("no mismatched chunk");
        assert_eq!(error.code(), orion_contracts::ErrorEnvelope::NOT_FOUND);
        assert_eq!(cursor(&worker).await.latest_committed_sequence, 1);
    }
    worker.server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn mismatched_complete_task_and_attempt_preserve_attempt_and_cursor() {
    let _guard = TEST_LOCK.lock().await;
    let mut worker = dispatched_worker().await;
    output(&mut worker.socket, &worker.claim, 1, "one").await;
    wait_sequence(&worker, 1).await;
    let before = cursor(&worker).await;
    for field in ["task_id", "attempt_id"] {
        let mut message = WsMessage::Complete {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: "worker01".to_owned(),
            task_id: worker.claim.task_id.clone(),
            attempt_id: worker.claim.attempt_id.clone(),
            lease_id: worker.claim.lease_id.clone(),
            success: true,
            exit_code: Some(0),
        };
        match &mut message {
            WsMessage::Complete {
                task_id,
                attempt_id,
                ..
            } => {
                if field == "task_id" {
                    *task_id = "task-other01".to_owned();
                } else {
                    *attempt_id = "att-other01".to_owned();
                }
            }
            _ => unreachable!(),
        }
        worker
            .socket
            .send(Message::Text(
                serde_json::to_string(&message).expect("complete").into(),
            ))
            .await
            .expect("send mismatched complete");
        assert_eq!(
            response(&mut worker.socket).await,
            Message::Text("stale_lease".to_owned().into()),
            "{field}"
        );
        assert_eq!(
            attempt_status(&worker.pool, &worker.claim.attempt_id).await,
            "leased"
        );
        assert_eq!(cursor(&worker).await.status, before.status, "{field}");
    }
    worker.server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn mismatched_complete_worker_and_lease_preserve_attempt_and_cursor() {
    let _guard = TEST_LOCK.lock().await;
    let mut worker = dispatched_worker().await;
    output(&mut worker.socket, &worker.claim, 1, "one").await;
    wait_sequence(&worker, 1).await;
    let before = cursor(&worker).await;
    for field in ["worker_id", "lease_id"] {
        let mut message = WsMessage::Complete {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: "worker01".to_owned(),
            task_id: worker.claim.task_id.clone(),
            attempt_id: worker.claim.attempt_id.clone(),
            lease_id: worker.claim.lease_id.clone(),
            success: true,
            exit_code: Some(0),
        };
        match &mut message {
            WsMessage::Complete {
                worker_id,
                lease_id,
                ..
            } => {
                if field == "worker_id" {
                    *worker_id = "worker02".to_owned();
                } else {
                    *lease_id = "lease-other01".to_owned();
                }
            }
            _ => unreachable!(),
        }
        worker
            .socket
            .send(Message::Text(
                serde_json::to_string(&message).expect("complete").into(),
            ))
            .await
            .expect("send mismatched complete");
        assert_eq!(
            response(&mut worker.socket).await,
            Message::Text("stale_lease".to_owned().into()),
            "{field}"
        );
        assert_eq!(
            attempt_status(&worker.pool, &worker.claim.attempt_id).await,
            "leased"
        );
        assert_eq!(cursor(&worker).await.status, before.status, "{field}");
    }
    worker.server.abort();
}
