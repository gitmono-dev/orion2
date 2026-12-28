use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use orion_contracts::{ErrorEnvelope, JwtClaims, SERVER_RUNNER_JWT_POLICY, WsMessage};
use orion_db::{
    ClaimResult, Clock, OrionDb, RandomIdGenerator, RegisterSession, SubmitTask, SystemClock,
};
use orion_server::AppState;
use orion_test_support::{InfraSession, encode_test_jwt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type Client = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

static TEST_LOCK: futures_util::lock::Mutex<()> = futures_util::lock::Mutex::new(());

fn unique(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    format!("{prefix}-{nanos}")
}

async fn health(address: SocketAddr) -> std::io::Result<String> {
    let mut stream = tokio::net::TcpStream::connect(address).await?;
    stream
        .write_all(b"GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .await?;
    let mut response = String::new();
    stream.read_to_string(&mut response).await?;
    Ok(response)
}

async fn wait_healthy(address: SocketAddr) {
    for _ in 0..100 {
        if let Ok(Ok(response)) =
            tokio::time::timeout(Duration::from_millis(250), health(address)).await
        {
            assert!(response.starts_with("HTTP/1.1 200"), "{response}");
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("server did not become healthy");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn second_app_state_conflicts_without_fencing_or_replacing_listener() {
    let _guard = TEST_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pool");
    orion_db::migrate(&pool).await.expect("migrate");
    let db = OrionDb::new(pool, SystemClock, RandomIdGenerator);
    let state = AppState::connect(&url, session.jwt_hmac_secret())
        .await
        .expect("app state");
    let first_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("first listener");
    let first_address = first_listener.local_addr().expect("first address");
    let first = tokio::spawn(serve(first_listener, state.clone()));
    wait_healthy(first_address).await;
    let environment_id = unique("env-app-state");
    let session_id = db
        .register_session(RegisterSession {
            environment_id,
            worker_id: "worker01".to_owned(),
            hostname: "worker-host01".to_owned(),
            credential_id: unique("cred-app-state"),
            request_id: unique("req-app-state"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("connected session");
    let second_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("second listener");
    let second_address = second_listener.local_addr().expect("second address");
    let err = tokio::time::timeout(
        Duration::from_secs(1),
        serve(second_listener, state.clone()),
    )
    .await
    .expect("second AppState did not conflict")
    .expect_err("second AppState unexpectedly listened");
    assert!(err.to_string().contains("conflict"), "{err}");
    assert!(
        tokio::net::TcpStream::connect(second_address)
            .await
            .is_err(),
        "second AppState left a listener behind"
    );
    let status: String =
        sqlx::query_scalar("SELECT status FROM worker_sessions WHERE session_id = $1")
            .bind(&session_id)
            .fetch_one(db.pool())
            .await
            .expect("session status");
    assert_eq!(status, "connected");
    let response = health(first_address).await.expect("first server health");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(!first.is_finished());
    first.abort();
}

async fn serve(listener: tokio::net::TcpListener, state: AppState) -> std::io::Result<()> {
    orion_server::serve(listener, state).await
}

async fn start_server(state: &AppState) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let address = listener.local_addr().expect("address");
    let state = state.clone();
    let server = tokio::spawn(async move {
        serve(listener, state).await.expect("serve");
    });
    (address, server)
}

async fn connect_worker(
    session: &InfraSession,
    address: SocketAddr,
    environment_id: &str,
    worker_id: &str,
) -> Client {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_secs() as i64;
    let claims = JwtClaims {
        iss: SERVER_RUNNER_JWT_POLICY.iss.to_owned(),
        aud: vec![SERVER_RUNNER_JWT_POLICY.aud.to_owned()],
        sub: worker_id.to_owned(),
        environment_id: environment_id.to_owned(),
        scope: "runner.connect".to_owned(),
        exp: now + 60,
        nbf: now,
        jti: unique("jti-restart"),
    };
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("worker jwt");
    let mut request = format!("ws://{address}/v1/workers")
        .into_client_request()
        .expect("worker request");
    request.headers_mut().insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {token}")).expect("authorization"),
    );
    request
        .headers_mut()
        .insert("x-request-id", HeaderValue::from_static("req-restart"));
    let (socket, _) = tokio_tungstenite::connect_async(request)
        .await
        .expect("worker websocket");
    socket
}

async fn register(socket: &mut Client, environment_id: &str, worker_id: &str) {
    let message = WsMessage::Register {
        namespace: "orion.v1".to_owned(),
        version: 1,
        worker_id: worker_id.to_owned(),
        hostname: "worker-host01".to_owned(),
        environment_id: environment_id.to_owned(),
    };
    socket
        .send(Message::Text(
            serde_json::to_string(&message)
                .expect("register JSON")
                .into(),
        ))
        .await
        .expect("register");
}

async fn next_task(socket: &mut Client) -> ClaimResult {
    let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .expect("task timeout")
        .expect("connection closed")
        .expect("task frame");
    let Message::Text(text) = message else {
        panic!("expected task, got {message:?}");
    };
    let value = serde_json::from_str(&text).expect("task JSON");
    let Ok(WsMessage::Task {
        task_id,
        attempt_id,
        lease_id,
        ..
    }) = orion_contracts::decode_ws_message(&value)
    else {
        panic!("expected task, got {text}");
    };
    ClaimResult {
        task_id,
        attempt_id,
        lease_id,
    }
}

async fn register_and_task(
    socket: &mut Client,
    environment_id: &str,
    worker_id: &str,
) -> ClaimResult {
    register(socket, environment_id, worker_id).await;
    next_task(socket).await
}

async fn lease_count(pool: &sqlx::PgPool, environment_id: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM dispatch_leases WHERE environment_id = $1")
        .bind(environment_id)
        .fetch_one(pool)
        .await
        .expect("lease count")
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn restart_replays_only_unexpired_lease_without_creating_another() {
    let _guard = TEST_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pool");
    orion_db::migrate(&pool).await.expect("migrate");
    let db = OrionDb::new(pool, SystemClock, RandomIdGenerator);
    let environment_id = unique("env-restart");
    let first_state = AppState::connect(&url, session.jwt_hmac_secret())
        .await
        .expect("first app state");
    let (first_address, first_server) = start_server(&first_state).await;
    wait_healthy(first_address).await;
    let first = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.clone(),
            idempotency_key: unique("idem-active"),
            targets: vec!["//app:active".to_owned()],
            source: None,
            request_id: unique("req-active"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("active task");
    let mut active_socket =
        connect_worker(&session, first_address, &environment_id, "worker01").await;
    let active = register_and_task(&mut active_socket, &environment_id, "worker01").await;
    assert_eq!(active.task_id, first.task_id);
    assert_eq!(active.attempt_id, first.attempt_id);
    let second = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.clone(),
            idempotency_key: unique("idem-expired"),
            targets: vec!["//app:expired".to_owned()],
            source: None,
            request_id: unique("req-expired"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("expired task");
    let mut expired_socket =
        connect_worker(&session, first_address, &environment_id, "worker02").await;
    let expired = register_and_task(&mut expired_socket, &environment_id, "worker02").await;
    assert_eq!(expired.task_id, second.task_id);
    assert_eq!(expired.attempt_id, second.attempt_id);
    assert_eq!(lease_count(db.pool(), &environment_id).await, 2);
    let session_id: String = sqlx::query_scalar(
        "SELECT session_id FROM worker_sessions WHERE environment_id = $1 AND worker_id = 'worker01'",
    )
    .bind(&environment_id)
    .fetch_one(db.pool())
    .await
    .expect("first session");
    first_server.abort();
    let _ = first_server.await;
    drop(active_socket);
    drop(expired_socket);
    let mut cleaned = false;
    for _ in 0..100 {
        let status: String =
            sqlx::query_scalar("SELECT status FROM worker_sessions WHERE session_id = $1")
                .bind(&session_id)
                .fetch_one(db.pool())
                .await
                .expect("old session cleanup");
        if status == "disconnected" {
            cleaned = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(cleaned, "old WebSocket cleanup did not finish");
    sqlx::query(
        "UPDATE dispatch_leases SET expires_at = now() - interval '1 second' WHERE lease_id = $1",
    )
    .bind(&expired.lease_id)
    .execute(db.pool())
    .await
    .expect("expire second lease");
    let manifest_key = format!("{environment_id}/{}/log/manifest.json", expired.attempt_id);
    sqlx::query(
        "UPDATE build_log_cursors
         SET status = 'complete', latest_committed_sequence = 1, manifest_object_key = $3
         WHERE environment_id = $1 AND attempt_id = $2",
    )
    .bind(&environment_id)
    .bind(&expired.attempt_id)
    .bind(&manifest_key)
    .execute(db.pool())
    .await
    .expect("complete expired log");
    let lease_status: String =
        sqlx::query_scalar("SELECT status FROM dispatch_leases WHERE lease_id = $1")
            .bind(&expired.lease_id)
            .fetch_one(db.pool())
            .await
            .expect("claimed but time-expired lease");
    assert_eq!(lease_status, "claimed");
    let err = db
        .get_active_lease(&environment_id, "worker02", SystemClock.now())
        .await
        .expect_err("time-expired lease must not be replayable");
    assert_eq!(err.code(), ErrorEnvelope::NOT_FOUND);
    sqlx::query("UPDATE worker_sessions SET status = 'connected' WHERE session_id = $1")
        .bind(&session_id)
        .execute(db.pool())
        .await
        .expect("connected session left by crash");

    let restarted_state = first_state.clone();
    let (restarted_address, restarted_server) = start_server(&restarted_state).await;
    wait_healthy(restarted_address).await;
    let status: String =
        sqlx::query_scalar("SELECT status FROM worker_sessions WHERE session_id = $1")
            .bind(&session_id)
            .fetch_one(db.pool())
            .await
            .expect("fenced session");
    assert_eq!(status, "disconnected");
    let mut active_socket =
        connect_worker(&session, restarted_address, &environment_id, "worker01").await;
    let replayed = register_and_task(&mut active_socket, &environment_id, "worker01").await;
    assert_eq!(replayed.lease_id, active.lease_id);
    assert_eq!(replayed.attempt_id, active.attempt_id);
    assert_eq!(lease_count(db.pool(), &environment_id).await, 2);
    orion_server::janitor_tick(&restarted_state)
        .await
        .expect("expire before worker registration");
    let (lease_status, attempt_status) = {
        let mut status = (String::new(), String::new());
        for _ in 0..100 {
            status = sqlx::query_as(
                "SELECT dispatch_leases.status, build_attempts.status
                 FROM dispatch_leases
                 JOIN build_attempts ON build_attempts.attempt_id = dispatch_leases.attempt_id
                 WHERE dispatch_leases.lease_id = $1",
            )
            .bind(&expired.lease_id)
            .fetch_one(db.pool())
            .await
            .expect("expired lease and attempt");
            if status.0 == "expired" && status.1 == "failed" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        status
    };
    assert_eq!(lease_status, "expired");
    assert_eq!(attempt_status, "failed");
    let mut expired_socket =
        connect_worker(&session, restarted_address, &environment_id, "worker02").await;
    register(&mut expired_socket, &environment_id, "worker02").await;
    let mut registered = false;
    for _ in 0..100 {
        let connected: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM worker_sessions
             WHERE environment_id = $1 AND worker_id = 'worker02' AND status = 'connected'",
        )
        .bind(&environment_id)
        .fetch_one(db.pool())
        .await
        .expect("registration status");
        if connected == 1 {
            registered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(registered, "worker02 did not register");
    let unexpected = tokio::time::timeout(Duration::from_millis(250), expired_socket.next()).await;
    assert!(
        unexpected.is_err(),
        "expired lease was resent: {unexpected:?}"
    );
    restarted_server.abort();
}
