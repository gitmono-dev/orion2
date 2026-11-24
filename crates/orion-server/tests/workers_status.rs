use std::io::{BufRead, BufReader, Read, Write};
use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::SinkExt;
use orion_contracts::{
    ErrorEnvelope, JwtClaims, SERVER_HTTP_JWT_POLICY, SERVER_RUNNER_JWT_POLICY,
    WorkerSessionListResponse, WsMessage,
};
use orion_db::{Clock, OrionDb, RandomIdGenerator, RegisterSession, SystemClock};
use orion_server::AppState;
use orion_test_support::{InfraSession, encode_test_jwt};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

static TEST_LOCK: futures_util::lock::Mutex<()> = futures_util::lock::Mutex::new(());

fn unique(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    format!("{prefix}-{nanos}")
}

fn http_token(secret: &str, environment_id: &str, scope: &str) -> String {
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
        jti: unique("jti-wstatus"),
    };
    encode_test_jwt(secret, &claims).expect("http jwt")
}

fn runner_token(secret: &str, environment_id: &str, worker_id: &str) -> String {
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
        jti: unique("jti-wrunner"),
    };
    encode_test_jwt(secret, &claims).expect("runner jwt")
}

async fn get_workers_status_raw(
    address: SocketAddr,
    query: &str,
    bearer: Option<String>,
    request_id: Option<&str>,
) -> (u16, String) {
    let query = query.to_owned();
    let auth_header = bearer
        .map(|tok| format!("authorization: Bearer {tok}\r\n"))
        .unwrap_or_default();
    let req_header = request_id
        .map(|value| format!("x-request-id: {value}\r\n"))
        .unwrap_or_default();
    tokio::task::spawn_blocking(move || {
        let path = if query.is_empty() {
            "/v1/workers/status".to_owned()
        } else {
            format!("/v1/workers/status?{query}")
        };
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n{auth_header}{req_header}\r\n"
        );
        let mut stream = std::net::TcpStream::connect(address).expect("HTTP connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("read timeout");
        stream.write_all(request.as_bytes()).expect("write request");
        let mut reader = BufReader::new(stream);
        let mut status_line = String::new();
        reader.read_line(&mut status_line).expect("status line");
        let status = status_line
            .split_whitespace()
            .nth(1)
            .expect("status code")
            .parse::<u16>()
            .expect("numeric status");
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).expect("header line");
            if line == "\r\n" || line.is_empty() {
                break;
            }
        }
        let mut body = String::new();
        reader.read_to_string(&mut body).expect("body");
        (status, body)
    })
    .await
    .expect("blocking http task")
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn list_workers_status_paginates_filters_reports_live_connected_and_isolates_envs() {
    let _guard = TEST_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pool");
    orion_db::migrate(&pool).await.expect("migrate");
    let db = OrionDb::new(pool, SystemClock, RandomIdGenerator);

    let env_a = unique("env-ws-a");
    let env_b = unique("env-ws-b");

    // Seed worker-a in env_a and mark it disconnected before server starts (serve() also marks stale sessions disconnected).
    let _sess_a = db
        .register_session(RegisterSession {
            environment_id: env_a.clone(),
            worker_id: "worker-a".to_owned(),
            hostname: "host-a".to_owned(),
            credential_id: "worker-a".to_owned(),
            request_id: unique("req-reg-a"),
            actor: "worker-a".to_owned(),
        })
        .await
        .expect("register worker-a");
    db.disconnect(&env_a, "worker-a", SystemClock.now())
        .await
        .expect("disconnect worker-a");

    // Seed worker-other in env_b to verify cross-environment isolation.
    let _sess_b = db
        .register_session(RegisterSession {
            environment_id: env_b.clone(),
            worker_id: "worker-other".to_owned(),
            hostname: "host-other".to_owned(),
            credential_id: "worker-other".to_owned(),
            request_id: unique("req-reg-other"),
            actor: "worker-other".to_owned(),
        })
        .await
        .expect("register worker-other");
    db.disconnect(&env_b, "worker-other", SystemClock.now())
        .await
        .expect("disconnect worker-other");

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

    // Wait briefly for server startup, then connect live WS worker-b in env_a.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let runner_jwt = runner_token(session.jwt_hmac_secret(), &env_a, "worker-b");
    let mut ws_req = format!("ws://{address}/v1/workers")
        .into_client_request()
        .expect("ws req");
    ws_req.headers_mut().insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {runner_jwt}")).expect("auth header"),
    );
    ws_req.headers_mut().insert(
        "x-request-id",
        HeaderValue::from_static("req-ws-register-b"),
    );
    let (mut ws_stream, _) = tokio_tungstenite::connect_async(ws_req)
        .await
        .expect("ws connect worker-b");
    let register = WsMessage::Register {
        namespace: "orion.v1".to_owned(),
        version: 1,
        worker_id: "worker-b".to_owned(),
        environment_id: env_a.clone(),
        hostname: "host-b".to_owned(),
    };
    ws_stream
        .send(Message::Text(
            serde_json::to_string(&register)
                .expect("encode register")
                .into(),
        ))
        .await
        .expect("send register");

    let read_tok_a = http_token(session.jwt_hmac_secret(), &env_a, "task.read");
    let write_tok_a = http_token(session.jwt_hmac_secret(), &env_a, "task.write");

    // Poll until worker-b registration commits and appears in WorkerRegistry.
    let mut observed_connected = false;
    for _ in 0..40 {
        let (status, body) = get_workers_status_raw(
            address,
            "status=connected",
            Some(read_tok_a.clone()),
            Some("req-poll"),
        )
        .await;
        if status == 200
            && let Ok(list) = serde_json::from_str::<WorkerSessionListResponse>(&body)
            && list
                .items
                .iter()
                .any(|w| w.worker_id == "worker-b" && w.connected)
        {
            observed_connected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        observed_connected,
        "live WS worker-b should appear as connected=true"
    );

    // 1. Auth rejections -> 401.
    let (status, _) = get_workers_status_raw(address, "", None, Some("req-nojwt")).await;
    assert_eq!(status, 401);
    let (status, _) =
        get_workers_status_raw(address, "", Some(write_tok_a), Some("req-badscope")).await;
    assert_eq!(status, 401);

    // 2. Pagination in worker_id ASC order (limit=1): worker-a (disconnected, connected=false), then worker-b (connected, connected=true).
    let (status, body) =
        get_workers_status_raw(address, "limit=1", Some(read_tok_a.clone()), Some("req-p1")).await;
    assert_eq!(status, 200, "{body}");
    let p1: WorkerSessionListResponse = serde_json::from_str(&body).expect("p1");
    p1.validate().expect("p1 valid");
    assert_eq!(p1.items.len(), 1);
    assert_eq!(p1.items[0].worker_id, "worker-a");
    assert_eq!(p1.items[0].status, "disconnected");
    assert!(!p1.items[0].connected);
    let cursor = p1.next_cursor.expect("p1 cursor");
    assert_eq!(cursor, "worker-b");

    let (status, body) = get_workers_status_raw(
        address,
        &format!("limit=1&cursor={cursor}"),
        Some(read_tok_a.clone()),
        Some("req-p2"),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let p2: WorkerSessionListResponse = serde_json::from_str(&body).expect("p2");
    p2.validate().expect("p2 valid");
    assert_eq!(p2.items.len(), 1);
    assert_eq!(p2.items[0].worker_id, "worker-b");
    assert_eq!(p2.items[0].status, "connected");
    assert!(p2.items[0].connected);
    assert!(p2.next_cursor.is_none());

    // 3. Cross-environment isolation: worker-other in env_b never appears.
    let (status, body) =
        get_workers_status_raw(address, "", Some(read_tok_a.clone()), Some("req-all")).await;
    assert_eq!(status, 200, "{body}");
    let all_a: WorkerSessionListResponse = serde_json::from_str(&body).expect("all_a");
    assert_eq!(all_a.items.len(), 2);
    assert!(all_a.items.iter().all(|w| w.worker_id != "worker-other"));

    // 4. Invalid / duplicate / unknown query params -> 400 invalid_request.
    for bad_query in [
        "limit=0",
        "limit=101",
        "limit=abc",
        "status=invalid",
        "cursor=../bad",
        "unknown=1",
        "limit=0&limit=10",
        "status=invalid&status=connected",
    ] {
        let (status, body) = get_workers_status_raw(
            address,
            bad_query,
            Some(read_tok_a.clone()),
            Some("req-bad"),
        )
        .await;
        assert_eq!(
            status, 400,
            "query '{bad_query}' should be 400, got: {body}"
        );
        let err: ErrorEnvelope = serde_json::from_str(&body).expect("err");
        assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
    }

    let _ = ws_stream.close(None).await;
    server.abort();
}
