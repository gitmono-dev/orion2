use std::io::{BufRead, BufReader, Write};
use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use orion_contracts::{
    JwtClaims, SERVER_HTTP_JWT_POLICY, SERVER_RUNNER_JWT_POLICY, SseEvent, WsMessage,
};
use orion_db::{ClaimResult, LogCursorRecord};
use orion_logs::AwsS3Config;
use orion_server::AppState;
use orion_test_support::{InfraSession, S3Connect, encode_test_jwt};
use sqlx::PgPool;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type Client = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

static TEST_LOCK: futures_util::lock::Mutex<()> = futures_util::lock::Mutex::new(());

struct Worker {
    session: InfraSession,
    pool: PgPool,
    address: SocketAddr,
    server: tokio::task::JoinHandle<()>,
    socket: Client,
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
    let environment_id = format!("env-sse-{}", unique());
    let seeded = cursor_db(&pool)
        .submit_task(orion_db::SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.clone(),
            idempotency_key: format!("idem-sse-{}", unique()),
            targets: vec!["//app:server".to_owned()],
            source: None,
            request_id: format!("req-sse-{}", unique()),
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
        jti: format!("jti-sse-{}", unique()),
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
        .insert("x-request-id", HeaderValue::from_static("req-ws-sse"));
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
        session,
        pool,
        address,
        server,
        socket,
        environment_id,
        claim,
    }
}

async fn output(socket: &mut Client, claim: &ClaimResult, sequence: u64) {
    let message = WsMessage::Output {
        namespace: "orion.v1".to_owned(),
        version: 1,
        worker_id: "worker01".to_owned(),
        task_id: claim.task_id.clone(),
        attempt_id: claim.attempt_id.clone(),
        lease_id: claim.lease_id.clone(),
        sequence,
        chunk: format!("chunk-{sequence}"),
    };
    socket
        .send(Message::Text(
            serde_json::to_string(&message).expect("output").into(),
        ))
        .await
        .expect("send output");
}

async fn complete(socket: &mut Client, claim: &ClaimResult) {
    let message = WsMessage::Complete {
        namespace: "orion.v1".to_owned(),
        version: 1,
        worker_id: "worker01".to_owned(),
        task_id: claim.task_id.clone(),
        attempt_id: claim.attempt_id.clone(),
        lease_id: claim.lease_id.clone(),
        success: true,
        exit_code: Some(0),
    };
    socket
        .send(Message::Text(
            serde_json::to_string(&message).expect("complete").into(),
        ))
        .await
        .expect("send complete");
}

async fn cursor(worker: &Worker) -> LogCursorRecord {
    cursor_db(&worker.pool)
        .get_log_cursor(&worker.environment_id, &worker.claim.attempt_id)
        .await
        .expect("cursor")
}

async fn wait_sequence(worker: &Worker, sequence: i64) {
    for _ in 0..100 {
        if cursor(worker).await.latest_committed_sequence == sequence {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("log sequence did not become {sequence}");
}

fn service_token(worker: &Worker, scope: &str) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_secs() as i64;
    let claims = JwtClaims {
        iss: SERVER_HTTP_JWT_POLICY.iss.to_owned(),
        aud: vec![SERVER_HTTP_JWT_POLICY.aud.to_owned()],
        sub: "service01".to_owned(),
        environment_id: worker.environment_id.clone(),
        scope: scope.to_owned(),
        exp: now + 60,
        nbf: now,
        jti: format!("jti-http-{}", unique()),
    };
    encode_test_jwt(worker.session.jwt_hmac_secret(), &claims).expect("service jwt")
}

async fn get_logs(
    address: SocketAddr,
    attempt_id: &str,
    resume: Option<(u64, u64)>,
    token: String,
    request_id: Option<&str>,
    expect_end: bool,
    timeout_ms: u64,
) -> String {
    let attempt_id = attempt_id.to_owned();
    let (after, last_event_id) = resume.unzip();
    let request_id = request_id
        .map(|value| format!("x-request-id: {value}\r\n"))
        .unwrap_or_default();
    tokio::task::spawn_blocking(move || {
        let mut path = format!("/v1/attempts/{attempt_id}/logs");
        if let Some(after) = after {
            path.push_str(&format!("?after={after}"));
        }
        let last = last_event_id
            .map(|value| format!("last-event-id: {value}\r\n"))
            .unwrap_or_default();
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nauthorization: Bearer {token}\r\n{request_id}{last}\r\n"
        );
        let mut stream = std::net::TcpStream::connect(address).expect("HTTP connect");
        stream
            .set_read_timeout(Some(Duration::from_millis(timeout_ms)))
            .expect("read timeout");
        stream.write_all(request.as_bytes()).expect("HTTP write");
        let mut reader = BufReader::new(stream);
        let mut response = String::new();
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => response.push_str(&line),
                Err(err)
                    if err.kind() == std::io::ErrorKind::WouldBlock
                        || err.kind() == std::io::ErrorKind::TimedOut =>
                {
                    assert!(!expect_end, "HTTP stream did not end: {response}");
                    break;
                }
                Err(err) => panic!("HTTP read: {err}"),
            }
        }
        response
    })
    .await
    .expect("HTTP client")
}

fn events(response: &str) -> Vec<SseEvent> {
    response
        .split("\n\n")
        .filter(|frame| frame.contains("event: "))
        .map(|frame| {
            let data = frame
                .lines()
                .find_map(|line| line.strip_prefix("data: "))
                .expect("event data");
            let value = serde_json::from_str(data).expect("event JSON");
            orion_contracts::decode_sse_event(&value).expect("valid event")
        })
        .collect()
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn paginated_history_live_resume_and_complete_are_not_duplicated() {
    let _guard = TEST_LOCK.lock().await;
    let mut worker = dispatched_worker().await;
    for sequence in 1..=51 {
        output(&mut worker.socket, &worker.claim, sequence).await;
    }
    wait_sequence(&worker, 51).await;
    let token = service_token(&worker, "log.read");
    let attempt_id = worker.claim.attempt_id.clone();
    let response = tokio::spawn(async move {
        get_logs(
            worker.address,
            &attempt_id,
            None,
            token,
            Some("req-sse-http"),
            true,
            10_000,
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    output(&mut worker.socket, &worker.claim, 52).await;
    wait_sequence(&worker, 52).await;
    complete(&mut worker.socket, &worker.claim).await;
    let response = response.await.expect("SSE response");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let received = events(&response);
    let chunks: Vec<u64> = received
        .iter()
        .filter_map(|event| match event {
            SseEvent::LogChunk { sequence, .. } => Some(*sequence),
            _ => None,
        })
        .collect();
    assert_eq!(chunks, (1..=52).collect::<Vec<_>>(), "{response}");
    let completions: Vec<u64> = received
        .iter()
        .filter_map(|event| match event {
            SseEvent::LogComplete { sequence, .. } => Some(*sequence),
            _ => None,
        })
        .collect();
    assert_eq!(completions, vec![52]);

    let response = get_logs(
        worker.address,
        &worker.claim.attempt_id,
        Some((52, 52)),
        service_token(&worker, "log.read"),
        Some("req-sse-http"),
        true,
        250,
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let resumed = events(&response);
    assert!(
        !resumed
            .iter()
            .any(|event| matches!(event, SseEvent::LogChunk { .. })),
        "resume replayed a chunk"
    );
    let completions: Vec<u64> = resumed
        .iter()
        .filter_map(|event| match event {
            SseEvent::LogComplete { sequence, .. } => Some(*sequence),
            _ => None,
        })
        .collect();
    assert_eq!(completions, vec![52]);
    worker.server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn logs_reject_wrong_environment_cursor_mismatch_and_scope() {
    let _guard = TEST_LOCK.lock().await;
    let worker = dispatched_worker().await;
    let other_attempt = cursor_db(&worker.pool)
        .submit_task(orion_db::SubmitTask {
            operation: Default::default(),
            environment_id: format!("env-other-{}", unique()),
            idempotency_key: format!("idem-other-{}", unique()),
            targets: vec!["//app:other".to_owned()],
            source: None,
            request_id: format!("req-other-{}", unique()),
            actor: "service01".to_owned(),
        })
        .await
        .expect("other environment attempt")
        .attempt_id;
    let response = get_logs(
        worker.address,
        &other_attempt,
        None,
        service_token(&worker, "log.read"),
        Some("req-sse-http"),
        false,
        2_000,
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 404"), "{response}");
    let response = get_logs(
        worker.address,
        &worker.claim.attempt_id,
        Some((1, 2)),
        service_token(&worker, "log.read"),
        Some("req-sse-http"),
        false,
        2_000,
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 400"), "{response}");
    let response = get_logs(
        worker.address,
        &worker.claim.attempt_id,
        None,
        service_token(&worker, "task.read"),
        Some("req-sse-http"),
        false,
        2_000,
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 401"), "{response}");
    for request_id in [None, Some("invalid/request")] {
        let response = get_logs(
            worker.address,
            &worker.claim.attempt_id,
            None,
            service_token(&worker, "log.read"),
            request_id,
            false,
            2_000,
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 400"), "{response}");
    }
    worker.server.abort();
}
