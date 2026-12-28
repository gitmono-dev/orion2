use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use orion_contracts::{
    ErrorEnvelope, JwtClaims, SERVER_HTTP_JWT_POLICY, SERVER_RUNNER_JWT_POLICY, TaskCancelResponse,
    TaskCreateRequest, TaskCreateResponse, TaskGetResponse, WsMessage, decode_ws_message,
};
use orion_logs::AwsS3Config;
use orion_server::AppState;
use orion_test_support::{InfraSession, S3Connect, encode_test_jwt};
use sqlx::PgPool;
use tokio::sync::{Barrier, Mutex, OnceCell};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type WsClient = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

static MIGRATED: OnceCell<()> = OnceCell::const_new();
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static TEST_LOCK: Mutex<()> = Mutex::const_new(());

fn unique(prefix: &str) -> String {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    format!("int08{prefix}{n:04}{nanos}")
}

fn aws_config(connect: &S3Connect) -> AwsS3Config {
    AwsS3Config {
        endpoint: connect.endpoint().to_owned(),
        bucket: connect.bucket().to_owned(),
        access_key_id: connect.access_key_id().to_owned(),
        secret: connect.secret().to_owned(),
    }
}

async fn ensure_migrated(session: &InfraSession) -> PgPool {
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pool");
    MIGRATED
        .get_or_init(|| async {
            orion_db::migrate(&pool).await.expect("migrate");
        })
        .await;
    pool
}

async fn spawn_app(session: &InfraSession) -> (SocketAddr, tokio::task::JoinHandle<()>) {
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
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let address = listener.local_addr().expect("local address");
    let server = tokio::spawn(async move {
        orion_server::serve(listener, state)
            .await
            .expect("serve app");
    });
    (address, server)
}

fn http_token(session: &InfraSession, environment_id: &str, scope: &str) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_secs() as i64;
    let claims = JwtClaims {
        iss: SERVER_HTTP_JWT_POLICY.iss.to_owned(),
        aud: vec![SERVER_HTTP_JWT_POLICY.aud.to_owned()],
        sub: "service01".to_owned(),
        environment_id: environment_id.to_owned(),
        scope: scope.to_owned(),
        exp: now + 60,
        nbf: now,
        jti: unique("jti"),
    };
    encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("http jwt")
}

fn runner_token(session: &InfraSession, worker_id: &str, environment_id: &str) -> String {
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
        jti: unique("jti"),
    };
    encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("runner jwt")
}

async fn http_request(
    address: SocketAddr,
    method: &str,
    path: &str,
    headers: &str,
    body: &str,
) -> String {
    let method = method.to_owned();
    let path = path.to_owned();
    let headers = headers.to_owned();
    let body = body.to_owned();
    tokio::time::timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || {
            let mut stream = TcpStream::connect(address).expect("connect app");
            let request = format!(
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n{headers}\r\n{body}"
            );
            stream.write_all(request.as_bytes()).expect("write request");
            let mut response = String::new();
            stream.read_to_string(&mut response).expect("read response");
            response
        }),
    )
    .await
    .expect("http timeout")
    .expect("http join")
}

fn response_body(response: &str) -> &str {
    response.split_once("\r\n\r\n").expect("HTTP body").1
}

async fn post_task(address: SocketAddr, token: &str, env: &str) -> TaskCreateResponse {
    let req = TaskCreateRequest {
        operation: Default::default(),
        namespace: "orion.v1".to_owned(),
        version: 1,
        environment_id: env.to_owned(),
        targets: vec!["//app:server".to_owned()],
        source: None,
    };
    let body = serde_json::to_string(&req).expect("req json");
    let headers = format!(
        "content-type: application/json\r\ncontent-length: {}\r\nauthorization: Bearer {token}\r\nx-request-id: {}\r\nidempotency-key: {}\r\n",
        body.len(),
        unique("req"),
        unique("idem")
    );
    let resp = http_request(address, "POST", "/v1/tasks", &headers, &body).await;
    assert!(resp.starts_with("HTTP/1.1 200 OK"), "{resp}");
    serde_json::from_str(response_body(&resp)).expect("create dto")
}

async fn post_cancel(
    address: SocketAddr,
    task_id: &str,
    token: &str,
    request_id: Option<&str>,
) -> String {
    let req_hdr = request_id
        .map(|id| format!("x-request-id: {id}\r\n"))
        .unwrap_or_default();
    let headers = format!("content-length: 0\r\nauthorization: Bearer {token}\r\n{req_hdr}");
    http_request(
        address,
        "POST",
        &format!("/v1/tasks/{task_id}/cancel"),
        &headers,
        "",
    )
    .await
}

async fn get_task(address: SocketAddr, task_id: &str, token: &str) -> TaskGetResponse {
    let headers = format!(
        "authorization: Bearer {token}\r\nx-request-id: {}\r\n",
        unique("req")
    );
    let resp = http_request(
        address,
        "GET",
        &format!("/v1/tasks/{task_id}"),
        &headers,
        "",
    )
    .await;
    assert!(resp.starts_with("HTTP/1.1 200 OK"), "{resp}");
    serde_json::from_str(response_body(&resp)).expect("get dto")
}

async fn connect_and_register(
    address: SocketAddr,
    token: &str,
    worker_id: &str,
    environment_id: &str,
) -> WsClient {
    let mut request = format!("ws://{address}/v1/workers")
        .into_client_request()
        .expect("ws request");
    request.headers_mut().insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {token}")).expect("auth header"),
    );
    request.headers_mut().insert(
        "x-request-id",
        HeaderValue::from_str(&unique("wsreq")).expect("req header"),
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(request)
        .await
        .expect("ws connect");
    let register = WsMessage::Register {
        namespace: "orion.v1".to_owned(),
        version: 1,
        worker_id: worker_id.to_owned(),
        hostname: "worker-host01".to_owned(),
        environment_id: environment_id.to_owned(),
    };
    send_ws(&mut socket, &register).await;
    socket
}

async fn send_ws(socket: &mut WsClient, message: &WsMessage) {
    let text = serde_json::to_string(message).expect("ws json");
    socket
        .send(Message::Text(text.into()))
        .await
        .expect("send ws");
}

async fn recv_text(socket: &mut WsClient) -> String {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .expect("ws frame timeout")
            .expect("ws closed")
            .expect("ws error");
        match frame {
            Message::Text(text) => return text.to_string(),
            Message::Ping(payload) => {
                let _ = socket.send(Message::Pong(payload)).await;
            }
            _ => {}
        }
    }
}

async fn recv_task(socket: &mut WsClient) -> (String, String, String) {
    let text = recv_text(socket).await;
    let value: serde_json::Value = serde_json::from_str(&text).expect("task json");
    match decode_ws_message(&value).expect("valid ws msg") {
        WsMessage::Task {
            task_id,
            attempt_id,
            lease_id,
            ..
        } => (task_id, attempt_id, lease_id),
        other => panic!("expected WsMessage::Task, got {other:?}"),
    }
}

async fn wait_disconnected(pool: &PgPool, environment_id: &str, worker_id: &str) {
    for _ in 0..60 {
        let connected: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM worker_sessions
             WHERE environment_id = $1 AND worker_id = $2 AND status = 'connected'",
        )
        .bind(environment_id)
        .bind(worker_id)
        .fetch_one(pool)
        .await
        .expect("session count");
        if connected == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("worker session did not disconnect in time");
}

async fn wait_attempt_status(
    pool: &PgPool,
    environment_id: &str,
    attempt_id: &str,
    expected: &str,
) {
    for _ in 0..60 {
        let status: Option<String> = sqlx::query_scalar(
            "SELECT status FROM build_attempts
             WHERE environment_id = $1 AND attempt_id = $2",
        )
        .bind(environment_id)
        .bind(attempt_id)
        .fetch_optional(pool)
        .await
        .expect("attempt status");
        if status.as_deref() == Some(expected) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("attempt {attempt_id} did not reach status {expected}");
}

async fn wait_committed_seq(pool: &PgPool, environment_id: &str, attempt_id: &str, expected: i64) {
    for _ in 0..60 {
        let seq: Option<i64> = sqlx::query_scalar(
            "SELECT latest_committed_sequence FROM build_log_cursors
             WHERE environment_id = $1 AND attempt_id = $2",
        )
        .bind(environment_id)
        .bind(attempt_id)
        .fetch_optional(pool)
        .await
        .expect("cursor seq");
        if seq == Some(expected) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("log sequence did not reach {expected}");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn cancel_running_task_delivers_ws_cancel_and_enforces_auth_404_409() {
    let _guard = TEST_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra");
    let pool = ensure_migrated(&session).await;
    let (address, server) = spawn_app(&session).await;

    let env = unique("envlive");
    let write_token = http_token(&session, &env, "task.write");
    let read_token = http_token(&session, &env, "task.read");
    let other_env_token = http_token(&session, &unique("envother"), "task.write");
    let worker_id = unique("worker");
    let r_token = runner_token(&session, &worker_id, &env);

    let created = post_task(address, &write_token, &env).await;
    let mut ws = connect_and_register(address, &r_token, &worker_id, &env).await;
    let (task_id, attempt_id, lease_id) = recv_task(&mut ws).await;
    assert_eq!(task_id, created.task_id);
    assert_eq!(attempt_id, created.attempt_id);

    send_ws(
        &mut ws,
        &WsMessage::Ack {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: worker_id.clone(),
            task_id: task_id.clone(),
            attempt_id: attempt_id.clone(),
            lease_id: lease_id.clone(),
            accepted: true,
        },
    )
    .await;
    wait_attempt_status(&pool, &env, &attempt_id, "running").await;

    // 1. Missing X-Request-Id -> 400 invalid_request.
    let no_req = post_cancel(address, &task_id, &write_token, None).await;
    assert!(no_req.starts_with("HTTP/1.1 400 Bad Request"), "{no_req}");

    // 2. Wrong scope (`task.read`) -> 401 invalid_jwt.
    let wrong_scope = post_cancel(address, &task_id, &read_token, Some(&unique("req"))).await;
    assert!(
        wrong_scope.starts_with("HTTP/1.1 401 Unauthorized"),
        "{wrong_scope}"
    );

    // 3. Cross-environment or nonexistent task -> 404 not_found.
    let cross_env = post_cancel(address, &task_id, &other_env_token, Some(&unique("req"))).await;
    assert!(
        cross_env.starts_with("HTTP/1.1 404 Not Found"),
        "{cross_env}"
    );
    let missing = post_cancel(
        address,
        &unique("missing"),
        &write_token,
        Some(&unique("req")),
    )
    .await;
    assert!(missing.starts_with("HTTP/1.1 404 Not Found"), "{missing}");

    // 4. Valid cancel -> 200 TaskCancelResponse AND active worker receives WsMessage::Cancel.
    let cancel_resp = post_cancel(address, &task_id, &write_token, Some(&unique("req"))).await;
    assert!(
        cancel_resp.starts_with("HTTP/1.1 200 OK"),
        "expected 200 OK, got: {cancel_resp}"
    );
    let dto: TaskCancelResponse =
        serde_json::from_str(response_body(&cancel_resp)).expect("cancel dto");
    dto.validate().expect("valid cancel dto");
    assert_eq!(dto.task_id, task_id);
    assert_eq!(dto.attempt_id.as_deref(), Some(attempt_id.as_str()));
    assert_eq!(dto.status, "cancelled");

    let cancel_text = recv_text(&mut ws).await;
    let cancel_val: serde_json::Value = serde_json::from_str(&cancel_text).expect("cancel json");
    match decode_ws_message(&cancel_val).expect("decode ws cancel") {
        WsMessage::Cancel {
            worker_id: c_worker,
            task_id: c_task,
            attempt_id: c_att,
            lease_id: c_lease,
            ..
        } => {
            assert_eq!(c_worker, worker_id);
            assert_eq!(c_task, task_id);
            assert_eq!(c_att, attempt_id);
            assert_eq!(c_lease, lease_id);
        }
        other => panic!("expected WsMessage::Cancel, got {other:?}"),
    }

    // 5. Repeat cancel on terminal cancelled task -> 409 conflict.
    let repeat = post_cancel(address, &task_id, &write_token, Some(&unique("req"))).await;
    assert!(repeat.starts_with("HTTP/1.1 409 Conflict"), "{repeat}");
    let repeat_err: ErrorEnvelope =
        serde_json::from_str(response_body(&repeat)).expect("conflict envelope");
    assert_eq!(repeat_err.code(), ErrorEnvelope::CONFLICT);

    let fetched = get_task(address, &task_id, &read_token).await;
    assert_eq!(fetched.status, "cancelled");

    server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn cancel_disconnected_worker_is_authoritative_and_not_redispatched_on_reconnect() {
    let _guard = TEST_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra");
    let pool = ensure_migrated(&session).await;
    let (address, server) = spawn_app(&session).await;

    let env = unique("envdisc");
    let write_token = http_token(&session, &env, "task.write");
    let read_token = http_token(&session, &env, "task.read");
    let worker_id = unique("worker");
    let r_token = runner_token(&session, &worker_id, &env);

    let first = post_task(address, &write_token, &env).await;
    let mut ws = connect_and_register(address, &r_token, &worker_id, &env).await;
    let (task_id, attempt_id, lease_id) = recv_task(&mut ws).await;
    assert_eq!(task_id, first.task_id);
    send_ws(
        &mut ws,
        &WsMessage::Ack {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: worker_id.clone(),
            task_id: task_id.clone(),
            attempt_id: attempt_id.clone(),
            lease_id,
            accepted: true,
        },
    )
    .await;
    wait_attempt_status(&pool, &env, &attempt_id, "running").await;

    // Disconnect worker before cancelling.
    let _ = ws.close(None).await;
    drop(ws);
    wait_disconnected(&pool, &env, &worker_id).await;

    // Cancel succeeds authoritatively with 200 even though worker is offline.
    let cancel_resp = post_cancel(address, &task_id, &write_token, Some(&unique("req"))).await;
    assert!(
        cancel_resp.starts_with("HTTP/1.1 200 OK"),
        "expected authoritative 200 OK while worker offline, got: {cancel_resp}"
    );
    let dto: TaskCancelResponse =
        serde_json::from_str(response_body(&cancel_resp)).expect("cancel dto");
    assert_eq!(dto.status, "cancelled");
    assert_eq!(
        get_task(address, &task_id, &read_token).await.status,
        "cancelled"
    );

    // Submit a brand-new task, then reconnect the same worker: ONLY the second task is dispatched.
    let second = post_task(address, &write_token, &env).await;
    let mut reconnected = connect_and_register(address, &r_token, &worker_id, &env).await;
    let (dispatched_task_id, _, _) = recv_task(&mut reconnected).await;
    assert_eq!(
        dispatched_task_id, second.task_id,
        "cancelled task must never be redispatched on worker reconnect"
    );

    server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn post_cancel_worker_output_target_status_and_complete_return_stale_lease() {
    let _guard = TEST_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra");
    let pool = ensure_migrated(&session).await;
    let (address, server) = spawn_app(&session).await;

    let env = unique("envstale");
    let write_token = http_token(&session, &env, "task.write");
    let read_token = http_token(&session, &env, "task.read");
    let worker_id = unique("worker");
    let r_token = runner_token(&session, &worker_id, &env);

    let created = post_task(address, &write_token, &env).await;
    let mut ws = connect_and_register(address, &r_token, &worker_id, &env).await;
    let (task_id, attempt_id, lease_id) = recv_task(&mut ws).await;
    assert_eq!(task_id, created.task_id);

    send_ws(
        &mut ws,
        &WsMessage::Ack {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: worker_id.clone(),
            task_id: task_id.clone(),
            attempt_id: attempt_id.clone(),
            lease_id: lease_id.clone(),
            accepted: true,
        },
    )
    .await;
    // Send valid initial output so log cursor exists and is writing.
    send_ws(
        &mut ws,
        &WsMessage::Output {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: worker_id.clone(),
            task_id: task_id.clone(),
            attempt_id: attempt_id.clone(),
            lease_id: lease_id.clone(),
            sequence: 1,
            chunk: "line 1\n".to_owned(),
        },
    )
    .await;
    wait_committed_seq(&pool, &env, &attempt_id, 1).await;

    // Cancel task and consume WsMessage::Cancel.
    let cancel_resp = post_cancel(address, &task_id, &write_token, Some(&unique("req"))).await;
    assert!(cancel_resp.starts_with("HTTP/1.1 200 OK"), "{cancel_resp}");
    let cancel_frame = recv_text(&mut ws).await;
    let cancel_val: serde_json::Value = serde_json::from_str(&cancel_frame).expect("cancel json");
    assert!(matches!(
        decode_ws_message(&cancel_val).expect("ws cancel"),
        WsMessage::Cancel { .. }
    ));

    // Late Output with revoked lease -> plaintext "stale_lease".
    send_ws(
        &mut ws,
        &WsMessage::Output {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: worker_id.clone(),
            task_id: task_id.clone(),
            attempt_id: attempt_id.clone(),
            lease_id: lease_id.clone(),
            sequence: 2,
            chunk: "late output\n".to_owned(),
        },
    )
    .await;
    assert_eq!(recv_text(&mut ws).await, ErrorEnvelope::STALE_LEASE);

    // Late TargetStatus with revoked lease -> plaintext "stale_lease".
    send_ws(
        &mut ws,
        &WsMessage::TargetStatus {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: worker_id.clone(),
            task_id: task_id.clone(),
            attempt_id: attempt_id.clone(),
            lease_id: lease_id.clone(),
            target_path: "//app:server".to_owned(),
            target_package: "app".to_owned(),
            target_name: "server".to_owned(),
            target_configuration: "cfg".to_owned(),
            category: "build".to_owned(),
            identifier: "late-id".to_owned(),
            action: "compile".to_owned(),
            status: "success".to_owned(),
        },
    )
    .await;
    assert_eq!(recv_text(&mut ws).await, ErrorEnvelope::STALE_LEASE);

    // Late Complete with revoked lease -> plaintext "stale_lease", task stays cancelled.
    send_ws(
        &mut ws,
        &WsMessage::Complete {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: worker_id.clone(),
            task_id: task_id.clone(),
            attempt_id: attempt_id.clone(),
            lease_id: lease_id.clone(),
            success: true,
            exit_code: Some(0),
        },
    )
    .await;
    assert_eq!(recv_text(&mut ws).await, ErrorEnvelope::STALE_LEASE);

    let fetched = get_task(address, &task_id, &read_token).await;
    assert_eq!(fetched.status, "cancelled");

    server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn concurrent_http_cancel_and_ws_complete_race_is_linearizable() {
    let _guard = TEST_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra");
    let pool = ensure_migrated(&session).await;
    let (address, server) = spawn_app(&session).await;

    for round in 0..6 {
        let env = unique("envrace");
        let write_token = http_token(&session, &env, "task.write");
        let read_token = http_token(&session, &env, "task.read");
        let worker_id = unique("worker");
        let r_token = runner_token(&session, &worker_id, &env);

        let created = post_task(address, &write_token, &env).await;
        let mut ws = connect_and_register(address, &r_token, &worker_id, &env).await;
        let (task_id, attempt_id, lease_id) = recv_task(&mut ws).await;
        assert_eq!(task_id, created.task_id);

        send_ws(
            &mut ws,
            &WsMessage::Ack {
                namespace: "orion.v1".to_owned(),
                version: 1,
                worker_id: worker_id.clone(),
                task_id: task_id.clone(),
                attempt_id: attempt_id.clone(),
                lease_id: lease_id.clone(),
                accepted: true,
            },
        )
        .await;
        send_ws(
            &mut ws,
            &WsMessage::Output {
                namespace: "orion.v1".to_owned(),
                version: 1,
                worker_id: worker_id.clone(),
                task_id: task_id.clone(),
                attempt_id: attempt_id.clone(),
                lease_id: lease_id.clone(),
                sequence: 1,
                chunk: format!("round-{round}\n"),
            },
        )
        .await;
        wait_committed_seq(&pool, &env, &attempt_id, 1).await;

        let barrier = Arc::new(Barrier::new(2));
        let b_http = Arc::clone(&barrier);
        let cancel_task_id = task_id.clone();
        let cancel_token = write_token.clone();
        let http_handle = tokio::spawn(async move {
            b_http.wait().await;
            post_cancel(
                address,
                &cancel_task_id,
                &cancel_token,
                Some(&unique("req")),
            )
            .await
        });

        let b_ws = Arc::clone(&barrier);
        let complete_msg = WsMessage::Complete {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: worker_id.clone(),
            task_id: task_id.clone(),
            attempt_id: attempt_id.clone(),
            lease_id: lease_id.clone(),
            success: true,
            exit_code: Some(0),
        };
        let ws_handle = tokio::spawn(async move {
            b_ws.wait().await;
            send_ws(&mut ws, &complete_msg).await;
            ws
        });

        let (cancel_resp, ws) = tokio::join!(http_handle, ws_handle);
        let cancel_resp = cancel_resp.expect("http cancel join");
        let mut ws = ws.expect("ws complete join");

        // Wait briefly for the WS complete processing to settle.
        if cancel_resp.starts_with("HTTP/1.1 200 OK") {
            let mut saw_stale = false;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            while tokio::time::Instant::now() < deadline && !saw_stale {
                if let Ok(Some(Ok(Message::Text(text)))) =
                    tokio::time::timeout(Duration::from_millis(250), ws.next()).await
                    && text.as_str() == ErrorEnvelope::STALE_LEASE
                {
                    saw_stale = true;
                }
            }
            assert!(
                saw_stale,
                "when cancel wins in round {round}, WS Complete must receive stale_lease"
            );
            assert_eq!(
                get_task(address, &task_id, &read_token).await.status,
                "cancelled"
            );
        } else if cancel_resp.starts_with("HTTP/1.1 409 Conflict") {
            let err: ErrorEnvelope =
                serde_json::from_str(response_body(&cancel_resp)).expect("conflict dto");
            assert_eq!(err.code(), ErrorEnvelope::CONFLICT);
            assert_eq!(
                get_task(address, &task_id, &read_token).await.status,
                "succeeded"
            );
        } else {
            panic!("unexpected cancel response in round {round}: {cancel_resp}");
        }
    }

    server.abort();
}

async fn start_gated_proxy(
    upstream: SocketAddr,
) -> (
    SocketAddr,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("proxy listener");
    let proxy_addr = listener.local_addr().expect("proxy addr");
    let (resume_tx, resume_rx) = tokio::sync::oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        let Ok((client, _)) = listener.accept().await else {
            return;
        };
        let Ok(server) = tokio::net::TcpStream::connect(upstream).await else {
            return;
        };
        let (mut client_read, mut client_write) = client.into_split();
        let (mut server_read, mut server_write) = server.into_split();
        let c2s = tokio::spawn(async move {
            let _ = tokio::io::copy(&mut client_read, &mut server_write).await;
        });
        let s2c = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            // Forward the HTTP 101 WebSocket upgrade response, then pause server->client reads.
            let mut buf = Vec::new();
            let mut tmp = [0u8; 1024];
            loop {
                match server_read.read(&mut tmp).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => {
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head_end = pos + 4;
                            let _ = client_write.write_all(&buf[..head_end]).await;
                            let tail = buf[head_end..].to_vec();
                            let _ = resume_rx.await;
                            if !tail.is_empty() {
                                let _ = client_write.write_all(&tail).await;
                            }
                            let _ = tokio::io::copy(&mut server_read, &mut client_write).await;
                            return;
                        }
                    }
                }
            }
        });
        let _ = tokio::join!(c2s, s2c);
    });
    (proxy_addr, resume_tx, handle)
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn cancel_with_backpressured_slow_worker_returns_200_within_bound() {
    let _guard = TEST_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra");
    let pool = ensure_migrated(&session).await;
    let (address, server) = spawn_app(&session).await;

    let env = unique("envsat");
    let write_token = http_token(&session, &env, "task.write");
    let read_token = http_token(&session, &env, "task.read");
    let worker_id = unique("worker");
    let r_token = runner_token(&session, &worker_id, &env);

    // Seed a task with a large target list (~20 KiB) so paused TCP reads backpressure quickly.
    let large_targets: Vec<String> = (0..256)
        .map(|i| format!("//pkg/subpkg/module_{i:04}:target_name_padding_abcdef_{i:04}"))
        .collect();
    let req = TaskCreateRequest {
        operation: Default::default(),
        namespace: "orion.v1".to_owned(),
        version: 1,
        environment_id: env.clone(),
        targets: large_targets,
        source: None,
    };
    let body = serde_json::to_string(&req).expect("req json");
    let headers = format!(
        "content-type: application/json\r\ncontent-length: {}\r\nauthorization: Bearer {write_token}\r\nx-request-id: {}\r\nidempotency-key: {}\r\n",
        body.len(),
        unique("req"),
        unique("idem")
    );
    let resp = http_request(address, "POST", "/v1/tasks", &headers, &body).await;
    assert!(resp.starts_with("HTTP/1.1 200 OK"), "{resp}");
    let created: TaskCreateResponse =
        serde_json::from_str(response_body(&resp)).expect("create dto");

    let (proxy_addr, resume_tx, proxy_task) = start_gated_proxy(address).await;
    let mut ws = connect_and_register(proxy_addr, &r_token, &worker_id, &env).await;

    // Wait for worker session to register and claim the task while server->client reads are paused.
    let mut reached_running = false;
    for _ in 0..60 {
        let status: Option<String> = sqlx::query_scalar(
            "SELECT status FROM tasks WHERE environment_id = $1 AND task_id = $2",
        )
        .bind(&env)
        .bind(&created.task_id)
        .fetch_optional(&pool)
        .await
        .expect("task status");
        if status.as_deref() == Some("running") {
            reached_running = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        reached_running,
        "worker did not claim task into running state"
    );

    // Flood Heartbeats (> WORKER_OUTBOUND_CAPACITY=256) with ~20 KiB Task frames while
    // server->client TCP reads are paused until the server genuinely hits the 256-slot outbound
    // saturation ceiling and disconnects the slow worker (same saturation proof as prd22).
    let hb = WsMessage::Heartbeat {
        namespace: "orion.v1".to_owned(),
        version: 1,
        worker_id: worker_id.clone(),
    };
    let hb_text = serde_json::to_string(&hb).expect("hb json");
    let mut saturated_disconnected = false;
    for batch in 0..4 {
        for _ in 0..260 {
            if ws
                .send(Message::Text(hb_text.clone().into()))
                .await
                .is_err()
            {
                break;
            }
        }
        for _ in 0..40 {
            let connected: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM worker_sessions
                 WHERE environment_id = $1 AND worker_id = $2 AND status = 'connected'",
            )
            .bind(&env)
            .bind(&worker_id)
            .fetch_one(&pool)
            .await
            .expect("connected session count");
            if connected == 0 {
                saturated_disconnected = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        if saturated_disconnected || batch == 3 {
            break;
        }
    }
    assert!(
        saturated_disconnected,
        "paused slow worker did not hit the bounded 256-frame outbound saturation ceiling"
    );

    // HTTP cancel must stay bounded and return 200 OK authoritatively after outbound saturation.
    let started = std::time::Instant::now();
    let cancel_resp = post_cancel(
        address,
        &created.task_id,
        &write_token,
        Some(&unique("req")),
    )
    .await;
    assert!(
        cancel_resp.starts_with("HTTP/1.1 200 OK"),
        "expected authoritative 200 OK under slow-worker saturation, got: {cancel_resp}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "cancel HTTP response exceeded bound: {:?}",
        started.elapsed()
    );
    let dto: TaskCancelResponse =
        serde_json::from_str(response_body(&cancel_resp)).expect("cancel dto");
    assert_eq!(dto.status, "cancelled");
    assert_eq!(
        get_task(address, &created.task_id, &read_token)
            .await
            .status,
        "cancelled"
    );

    let _ = resume_tx.send(());
    drop(ws);
    proxy_task.abort();
    server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn cancel_concurrent_with_dispatch_never_delivers_task_after_cancel() {
    let _guard = TEST_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra");
    let pool = ensure_migrated(&session).await;
    let (address, server) = spawn_app(&session).await;

    let mut cancel_frames_observed = 0usize;

    for round in 0..8 {
        let env = unique("envord");
        let write_token = http_token(&session, &env, "task.write");
        let read_token = http_token(&session, &env, "task.read");
        let worker_id = unique("worker");
        let r_token = runner_token(&session, &worker_id, &env);

        // First establish a live active lease so Cancel MUST be delivered to this worker.
        let created = post_task(address, &write_token, &env).await;
        let mut ws = connect_and_register(address, &r_token, &worker_id, &env).await;
        let (task_id, attempt_id, lease_id) = recv_task(&mut ws).await;
        assert_eq!(task_id, created.task_id);
        send_ws(
            &mut ws,
            &WsMessage::Ack {
                namespace: "orion.v1".to_owned(),
                version: 1,
                worker_id: worker_id.clone(),
                task_id: task_id.clone(),
                attempt_id: attempt_id.clone(),
                lease_id: lease_id.clone(),
                accepted: true,
            },
        )
        .await;
        wait_attempt_status(&pool, &env, &attempt_id, "running").await;

        let last_seen_before: f64 = sqlx::query_scalar(
            "SELECT EXTRACT(EPOCH FROM last_seen_at)::double precision FROM worker_sessions
             WHERE environment_id = $1 AND worker_id = $2 AND status = 'connected'",
        )
        .bind(&env)
        .bind(&worker_id)
        .fetch_one(&pool)
        .await
        .expect("last_seen before");
        tokio::time::sleep(Duration::from_millis(10)).await;

        // Race a burst of Heartbeats (triggering `try_dispatch` on the active lease) directly
        // against HTTP `POST /v1/tasks/{task_id}/cancel` (`try_send_cancel`).
        let barrier = Arc::new(Barrier::new(2));
        let b_cancel = Arc::clone(&barrier);
        let tid_c = task_id.clone();
        let tok_c = write_token.clone();
        let cancel_handle = tokio::spawn(async move {
            b_cancel.wait().await;
            post_cancel(address, &tid_c, &tok_c, Some(&unique("req"))).await
        });

        let b_hb = Arc::clone(&barrier);
        let hb_msg = WsMessage::Heartbeat {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: worker_id.clone(),
        };
        let ws_handle = tokio::spawn(async move {
            b_hb.wait().await;
            for _ in 0..4 {
                send_ws(&mut ws, &hb_msg).await;
            }
            ws
        });

        let (cancel_resp, ws) = tokio::join!(cancel_handle, ws_handle);
        let cancel_resp = cancel_resp.expect("cancel join");
        let mut ws = ws.expect("ws join");
        assert!(cancel_resp.starts_with("HTTP/1.1 200 OK"), "{cancel_resp}");

        // Stage 1 FIFO incoming-stream barrier: `run_connection` handles `incoming.next()`
        // strictly sequentially, so `Pong("drain-fence")` cannot arrive until ALL 4 raced
        // Heartbeats (and their `try_dispatch` calls) have completely finished.
        let fence_payload = format!("drain-fence-{round}").into_bytes();
        ws.send(Message::Ping(fence_payload.clone().into()))
            .await
            .expect("send ping drain fence");

        let mut saw_cancel = false;
        let mut saw_pong_fence = false;
        let mut saw_second_task = false;
        let mut second_task_id: Option<String> = None;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline && !saw_second_task {
            match tokio::time::timeout(Duration::from_millis(500), ws.next()).await {
                Ok(Some(Ok(Message::Text(text)))) => {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&text)
                        && let Ok(msg) = decode_ws_message(&val)
                    {
                        match msg {
                            WsMessage::Cancel {
                                lease_id: c_lease, ..
                            } => {
                                assert_eq!(c_lease, lease_id);
                                saw_cancel = true;
                            }
                            WsMessage::Task {
                                task_id: t_id,
                                lease_id: t_lease,
                                ..
                            } => {
                                if second_task_id.as_deref() == Some(t_id.as_str()) {
                                    saw_second_task = true;
                                } else {
                                    assert!(
                                        !saw_cancel,
                                        "round {round}: revoked Task ({t_id}/{t_lease}) arrived AFTER Cancel!"
                                    );
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Ok(Some(Ok(Message::Pong(payload)))) => {
                    if payload.as_ref() == fence_payload.as_slice() && !saw_pong_fence {
                        saw_pong_fence = true;
                        // Stage 2 FIFO outbound-channel barrier: ONLY after all 4 Heartbeats and
                        // `POST /cancel` have finished, submit a second task so its `WsMessage::Task`
                        // is strictly behind every earlier enqueued message in `tasks.messages`.
                        let second = post_task(address, &write_token, &env).await;
                        second_task_id = Some(second.task_id);
                    }
                }
                Ok(Some(Ok(Message::Ping(p)))) => {
                    let _ = ws.send(Message::Pong(p)).await;
                }
                _ => break,
            }
        }
        let last_seen_after: f64 = sqlx::query_scalar(
            "SELECT EXTRACT(EPOCH FROM last_seen_at)::double precision FROM worker_sessions
             WHERE environment_id = $1 AND worker_id = $2
             ORDER BY connected_at DESC LIMIT 1",
        )
        .bind(&env)
        .bind(&worker_id)
        .fetch_one(&pool)
        .await
        .expect("last_seen after");
        assert!(
            last_seen_after > last_seen_before,
            "round {round}: raced Heartbeats were not processed by server"
        );
        assert!(
            saw_pong_fence,
            "round {round}: Ping/Pong incoming-stream drain fence did not complete"
        );
        assert!(
            saw_cancel,
            "round {round}: expected WsMessage::Cancel for active lease {lease_id}"
        );
        assert!(
            saw_second_task,
            "round {round}: FIFO outbound sentinel task did not arrive to confirm full drain"
        );
        cancel_frames_observed += 1;
        assert_eq!(
            get_task(address, &created.task_id, &read_token)
                .await
                .status,
            "cancelled"
        );
    }

    assert_eq!(cancel_frames_observed, 8);
    server.abort();
}
