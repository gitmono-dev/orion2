use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use orion_contracts::{JwtClaims, SERVER_RUNNER_JWT_POLICY, WsMessage};
use orion_db::ClaimResult;
use orion_server::AppState;
use orion_test_support::{InfraSession, encode_test_jwt};
use sqlx::PgPool;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type Client = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

static TEST_LOCK: futures_util::lock::Mutex<()> = futures_util::lock::Mutex::new(());

async fn pool() -> PgPool {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pool");
    orion_db::migrate(&pool).await.expect("migrate");
    pool
}

fn unique() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_nanos()
        .to_string()
}

async fn dispatched_worker() -> (
    PgPool,
    tokio::task::JoinHandle<()>,
    Client,
    String,
    ClaimResult,
) {
    let pool = pool().await;
    let session = InfraSession::from_env().expect("test infra");
    let environment_id = format!("env-ack-{}", unique());
    let db = orion_db::OrionDb::new(
        pool.clone(),
        orion_db::SystemClock,
        orion_db::RandomIdGenerator,
    );
    let seeded = db
        .submit_task(orion_db::SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.clone(),
            idempotency_key: format!("idem-ack-{}", unique()),
            targets: vec!["//app:server".to_owned()],
            source: None,
            request_id: format!("req-ack-{}", unique()),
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
        jti: format!("jti-ack-{}", unique()),
    };
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let state = AppState::connect(&url, session.jwt_hmac_secret())
        .await
        .expect("app state");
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
        .insert("x-request-id", HeaderValue::from_static("req-ws-ack"));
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
    (pool, server, socket, environment_id, claim)
}

async fn ack(socket: &mut Client, claim: &ClaimResult, accepted: bool) {
    let message = WsMessage::Ack {
        namespace: "orion.v1".to_owned(),
        version: 1,
        worker_id: "worker01".to_owned(),
        task_id: claim.task_id.clone(),
        attempt_id: claim.attempt_id.clone(),
        lease_id: claim.lease_id.clone(),
        accepted,
    };
    socket
        .send(Message::Text(
            serde_json::to_string(&message).expect("ack").into(),
        ))
        .await
        .expect("send ack");
}

async fn target_status(socket: &mut Client, claim: &ClaimResult, status: &str) {
    let message = WsMessage::TargetStatus {
        namespace: "orion.v1".to_owned(),
        version: 1,
        worker_id: "worker01".to_owned(),
        task_id: claim.task_id.clone(),
        attempt_id: claim.attempt_id.clone(),
        lease_id: claim.lease_id.clone(),
        target_path: "//app:server".to_owned(),
        target_package: "app".to_owned(),
        target_name: "server".to_owned(),
        target_configuration: "linux-x86_64".to_owned(),
        category: "build".to_owned(),
        identifier: "default".to_owned(),
        action: "run".to_owned(),
        status: status.to_owned(),
    };
    socket
        .send(Message::Text(
            serde_json::to_string(&message)
                .expect("target status")
                .into(),
        ))
        .await
        .expect("send target status");
}

async fn read_target_status(
    pool: &PgPool,
    environment_id: &str,
    attempt_id: &str,
) -> orion_db::TargetStatusRecord {
    let db = orion_db::OrionDb::new(
        pool.clone(),
        orion_db::SystemClock,
        orion_db::RandomIdGenerator,
    );
    for _ in 0..40 {
        let result = db
            .list_target_statuses(
                environment_id,
                attempt_id,
                orion_db::TargetStatusListQuery {
                    limit: Some(50),
                    cursor: None,
                },
            )
            .await
            .expect("target status list");
        if let Some(record) = result.items.into_iter().next() {
            return record;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("target status was not written");
}

async fn attempt_status(pool: &PgPool, attempt_id: &str) -> String {
    sqlx::query_scalar("SELECT status FROM build_attempts WHERE attempt_id = $1")
        .bind(attempt_id)
        .fetch_one(pool)
        .await
        .expect("attempt status")
}

async fn lease_status(pool: &PgPool, lease_id: &str) -> String {
    sqlx::query_scalar("SELECT status FROM dispatch_leases WHERE lease_id = $1")
        .bind(lease_id)
        .fetch_one(pool)
        .await
        .expect("lease status")
}

async fn wait_lease_status(pool: &PgPool, lease_id: &str, expected: &str) {
    for _ in 0..40 {
        if lease_status(pool, lease_id).await == expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("lease did not become {expected}");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn accepted_ack_marks_attempt_running() {
    let _guard = TEST_LOCK.lock().await;
    let (pool, server, mut socket, _environment_id, claim) = dispatched_worker().await;
    ack(&mut socket, &claim, true).await;
    wait_lease_status(&pool, &claim.lease_id, "acked").await;
    assert_eq!(attempt_status(&pool, &claim.attempt_id).await, "running");
    server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn rejected_ack_releases_lease_and_requeues_attempt() {
    let _guard = TEST_LOCK.lock().await;
    let (pool, server, mut socket, _environment_id, claim) = dispatched_worker().await;
    ack(&mut socket, &claim, false).await;
    wait_lease_status(&pool, &claim.lease_id, "released").await;
    assert_eq!(attempt_status(&pool, &claim.attempt_id).await, "pending");
    server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn expired_ack_is_stale_without_changing_statuses() {
    let _guard = TEST_LOCK.lock().await;
    let (pool, server, mut socket, _environment_id, claim) = dispatched_worker().await;
    let before: String = sqlx::query_scalar(
        "UPDATE dispatch_leases SET expires_at = NOW() - INTERVAL '1 second'
         WHERE lease_id = $1 RETURNING expires_at::text",
    )
    .bind(&claim.lease_id)
    .fetch_one(&pool)
    .await
    .expect("expire lease");
    ack(&mut socket, &claim, true).await;
    let response = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .expect("stale response timeout")
        .expect("connection")
        .expect("stale response");
    assert_eq!(response, Message::Text("stale_lease".to_owned().into()));
    assert_eq!(attempt_status(&pool, &claim.attempt_id).await, "leased");
    assert_eq!(lease_status(&pool, &claim.lease_id).await, "claimed");
    let after: String =
        sqlx::query_scalar("SELECT expires_at::text FROM dispatch_leases WHERE lease_id = $1")
            .bind(&claim.lease_id)
            .fetch_one(&pool)
            .await
            .expect("expiry");
    assert_eq!(after, before);
    server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn mismatched_ack_identifiers_are_stale_without_changing_attempt() {
    let _guard = TEST_LOCK.lock().await;
    let (pool, server, mut socket, _environment_id, claim) = dispatched_worker().await;
    for field in ["task_id", "attempt_id", "worker_id", "lease_id"] {
        let mut message = WsMessage::Ack {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: "worker01".to_owned(),
            task_id: claim.task_id.clone(),
            attempt_id: claim.attempt_id.clone(),
            lease_id: claim.lease_id.clone(),
            accepted: true,
        };
        match &mut message {
            WsMessage::Ack {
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
        socket
            .send(Message::Text(
                serde_json::to_string(&message).expect("ack").into(),
            ))
            .await
            .expect("send mismatched ack");
        let response = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .expect("stale response timeout")
            .expect("connection")
            .expect("stale response");
        assert_eq!(
            response,
            Message::Text("stale_lease".to_owned().into()),
            "{field}"
        );
        assert_eq!(attempt_status(&pool, &claim.attempt_id).await, "leased");
        assert_eq!(lease_status(&pool, &claim.lease_id).await, "claimed");
    }
    server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn target_status_is_listed_and_expiry_preserves_existing_row() {
    let _guard = TEST_LOCK.lock().await;
    let (pool, server, mut socket, environment_id, claim) = dispatched_worker().await;
    target_status(&mut socket, &claim, "running").await;
    let before = read_target_status(&pool, &environment_id, &claim.attempt_id).await;
    assert_eq!(before.status, "running");
    assert_eq!(before.task_id, claim.task_id);
    assert_eq!(before.target_path, "//app:server");
    assert_eq!(before.target_package, "app");
    assert_eq!(before.target_name, "server");
    assert_eq!(before.target_configuration, "linux-x86_64");
    assert_eq!(before.category, "build");
    assert_eq!(before.identifier, "default");
    assert_eq!(before.action, "run");

    sqlx::query(
        "UPDATE dispatch_leases SET expires_at = NOW() - INTERVAL '1 second'
         WHERE lease_id = $1",
    )
    .bind(&claim.lease_id)
    .execute(&pool)
    .await
    .expect("expire lease");
    target_status(&mut socket, &claim, "failed").await;
    let response = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .expect("stale response timeout")
        .expect("connection")
        .expect("stale response");
    assert_eq!(response, Message::Text("stale_lease".to_owned().into()));
    let after = read_target_status(&pool, &environment_id, &claim.attempt_id).await;
    assert_eq!(after.status, before.status);
    assert_eq!(after.updated_at, before.updated_at);
    server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn mismatched_target_task_and_attempt_preserve_existing_status() {
    let _guard = TEST_LOCK.lock().await;
    let (pool, server, mut socket, environment_id, claim) = dispatched_worker().await;
    target_status(&mut socket, &claim, "running").await;
    let before = read_target_status(&pool, &environment_id, &claim.attempt_id).await;
    for field in ["task_id", "attempt_id"] {
        let mut message = WsMessage::TargetStatus {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: "worker01".to_owned(),
            task_id: claim.task_id.clone(),
            attempt_id: claim.attempt_id.clone(),
            lease_id: claim.lease_id.clone(),
            target_path: "//app:server".to_owned(),
            target_package: "app".to_owned(),
            target_name: "server".to_owned(),
            target_configuration: "linux-x86_64".to_owned(),
            category: "build".to_owned(),
            identifier: "default".to_owned(),
            action: "run".to_owned(),
            status: "failed".to_owned(),
        };
        match &mut message {
            WsMessage::TargetStatus {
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
        socket
            .send(Message::Text(
                serde_json::to_string(&message)
                    .expect("target status")
                    .into(),
            ))
            .await
            .expect("send mismatched target status");
        let response = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .expect("stale response timeout")
            .expect("connection")
            .expect("stale response");
        assert_eq!(
            response,
            Message::Text("stale_lease".to_owned().into()),
            "{field}"
        );
        let after = read_target_status(&pool, &environment_id, &claim.attempt_id).await;
        assert_eq!(after.status, before.status, "{field}");
        assert_eq!(after.updated_at, before.updated_at, "{field}");
    }
    server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn mismatched_target_worker_and_lease_preserve_existing_status() {
    let _guard = TEST_LOCK.lock().await;
    let (pool, server, mut socket, environment_id, claim) = dispatched_worker().await;
    target_status(&mut socket, &claim, "running").await;
    let before = read_target_status(&pool, &environment_id, &claim.attempt_id).await;
    for field in ["worker_id", "lease_id"] {
        let mut message = WsMessage::TargetStatus {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: "worker01".to_owned(),
            task_id: claim.task_id.clone(),
            attempt_id: claim.attempt_id.clone(),
            lease_id: claim.lease_id.clone(),
            target_path: "//app:server".to_owned(),
            target_package: "app".to_owned(),
            target_name: "server".to_owned(),
            target_configuration: "linux-x86_64".to_owned(),
            category: "build".to_owned(),
            identifier: "default".to_owned(),
            action: "run".to_owned(),
            status: "failed".to_owned(),
        };
        match &mut message {
            WsMessage::TargetStatus {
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
        socket
            .send(Message::Text(
                serde_json::to_string(&message)
                    .expect("target status")
                    .into(),
            ))
            .await
            .expect("send mismatched target status");
        let response = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .expect("stale response timeout")
            .expect("connection")
            .expect("stale response");
        assert_eq!(
            response,
            Message::Text("stale_lease".to_owned().into()),
            "{field}"
        );
        let after = read_target_status(&pool, &environment_id, &claim.attempt_id).await;
        assert_eq!(after.status, before.status, "{field}");
        assert_eq!(after.updated_at, before.updated_at, "{field}");
    }
    server.abort();
}
