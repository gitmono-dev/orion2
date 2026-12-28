use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use orion_contracts::{
    JwtClaims, ORION_V1_NAMESPACE, ORION_V1_SCHEMA_VERSION, SERVER_RUNNER_JWT_POLICY, WsMessage,
    decode_ws_message,
};
use orion_worker::{
    CredentialProvider, IncomingFrame, ManagedWsEvent, ReconnectBackoff, ServerErrorCode,
    WorkerConfig, WsClient, WsError, WsSessionEvent, decode_server_text_frame,
};
use rustls::ServerConfig;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::{WebSocketStream, accept_hdr_async};

const TEST_SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";

fn now_unix() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_secs(),
    )
    .expect("unix i64")
}

fn sign_runner_jwt(worker_id: &str, env_id: &str, nbf: i64, exp: i64, jti: &str) -> String {
    let claims = JwtClaims {
        iss: SERVER_RUNNER_JWT_POLICY.iss.to_owned(),
        aud: vec![SERVER_RUNNER_JWT_POLICY.aud.to_owned()],
        sub: worker_id.to_owned(),
        environment_id: env_id.to_owned(),
        scope: "runner.connect".to_owned(),
        nbf,
        exp,
        jti: jti.to_owned(),
    };
    encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(TEST_SECRET.as_bytes()),
    )
    .expect("sign jwt")
}

fn make_client_with_jwt_file(addr: SocketAddr, jwt_path: &std::path::Path) -> WsClient {
    let env = BTreeMap::from([
        (
            "ORION_WORKER_SERVER_WS_URL".to_owned(),
            format!("ws://{addr}/v1/workers"),
        ),
        ("ORION_WORKER_ID".to_owned(), "worker-01".to_owned()),
        ("ORION_WORKER_ENVIRONMENT_ID".to_owned(), "env01".to_owned()),
        ("ORION_WORKER_HOSTNAME".to_owned(), "node-01".to_owned()),
        (
            "ORION_WORKER_JWT_FILE".to_owned(),
            jwt_path.display().to_string(),
        ),
    ]);
    let cfg = WorkerConfig::from_env_map(&env).expect("valid config");
    let creds = CredentialProvider::from_config(&cfg).expect("provider");
    WsClient::from_config(&cfg, creds).expect("ws client")
}

async fn spawn_ws_server<F, Fut>(handler: F) -> SocketAddr
where
    F: Fn(TcpStream) -> Fut + Clone + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let h = handler.clone();
            tokio::spawn(async move {
                h(stream).await;
            });
        }
    });
    addr
}

#[allow(clippy::result_large_err)]
async fn accept_with_captured_headers<S>(
    stream: S,
    reject_status: Option<StatusCode>,
) -> Option<(String, String, WebSocketStream<S>)>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let captured = Arc::new(std::sync::Mutex::new((String::new(), String::new())));
    let captured_cb = Arc::clone(&captured);

    let ws_res = accept_hdr_async(
        stream,
        move |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
            let auth = req
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let req_id = req
                .headers()
                .get("x-request-id")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            if let Ok(mut guard) = captured_cb.lock() {
                *guard = (auth, req_id);
            }
            if let Some(status) = reject_status {
                let mut err_resp = ErrorResponse::new(None);
                *err_resp.status_mut() = status;
                return Err(err_resp);
            }
            Ok(resp)
        },
    )
    .await;

    let ws = ws_res.ok()?;
    let (auth, req_id) = captured.lock().expect("lock").clone();
    Some((auth, req_id, ws))
}

#[test]
fn decode_all_six_plaintext_error_codes_and_json_frames() {
    let cases = [
        ("invalid_jwt", ServerErrorCode::InvalidJwt),
        ("conflict", ServerErrorCode::Conflict),
        ("stale_lease", ServerErrorCode::StaleLease),
        ("unavailable", ServerErrorCode::Unavailable),
        ("not_found", ServerErrorCode::NotFound),
        ("invalid_request", ServerErrorCode::InvalidRequest),
    ];
    for (raw, expected) in cases {
        assert_eq!(
            decode_server_text_frame(raw).expect("decode plaintext"),
            IncomingFrame::ServerError(expected)
        );
    }

    let task = WsMessage::Task {
        operation: Default::default(),
        namespace: ORION_V1_NAMESPACE.to_owned(),
        version: ORION_V1_SCHEMA_VERSION,
        worker_id: "worker-01".to_owned(),
        environment_id: "env01".to_owned(),
        task_id: "task-01".to_owned(),
        attempt_id: "att-01".to_owned(),
        lease_id: "lease-01".to_owned(),
        targets: vec!["//smoke:ok".to_owned()],
        source: None,
    };
    let json = serde_json::to_string(&task).expect("json");
    assert_eq!(
        decode_server_text_frame(&json).expect("decode json"),
        IncomingFrame::Message(Box::new(task))
    );

    assert!(decode_server_text_frame("unknown_code").is_err());
    assert!(decode_server_text_frame("{not-json").is_err());
}

#[tokio::test]
async fn ws_plaintext_error_codes_and_register_conflict() {
    let dir = TempDir::new().expect("tempdir");
    let jwt_path = dir.path().join("worker.jwt");
    let now = now_unix();
    fs::write(
        &jwt_path,
        sign_runner_jwt("worker-01", "env01", now, now + 300, "jti-1"),
    )
    .expect("write jwt");

    let seen_req_ids = Arc::new(Mutex::new(Vec::<String>::new()));
    let lifecycle_log = Arc::new(Mutex::new(Vec::<String>::new()));
    let conn_count = Arc::new(AtomicUsize::new(0));
    let seen_clone = Arc::clone(&seen_req_ids);
    let lifecycle_clone = Arc::clone(&lifecycle_log);
    let count_clone = Arc::clone(&conn_count);

    let addr = spawn_ws_server(move |stream: TcpStream| {
        let seen = Arc::clone(&seen_clone);
        let lifecycle = Arc::clone(&lifecycle_clone);
        let count = Arc::clone(&count_clone);
        async move {
            let Some((auth, req_id, mut socket)) = accept_with_captured_headers(stream, None).await
            else {
                return;
            };
            assert!(auth.starts_with("Bearer "), "missing Bearer auth header");
            assert!(!req_id.is_empty(), "missing X-Request-Id header");
            seen.lock().await.push(req_id);
            let idx = count.fetch_add(1, Ordering::SeqCst);
            lifecycle.lock().await.push(format!("open-{idx}"));

            let first = socket.next().await.expect("register").expect("ok");
            let Message::Text(reg_text) = first else {
                panic!("expected text register frame");
            };
            let val: serde_json::Value = serde_json::from_str(&reg_text).expect("json");
            let msg = decode_ws_message(&val).expect("valid register");
            assert!(matches!(msg, WsMessage::Register { .. }));

            if idx == 0 {
                // Server rejects duplicate session with plaintext `conflict`
                let _ = socket
                    .send(Message::Text("conflict".to_owned().into()))
                    .await;
                while let Some(Ok(frame)) = socket.next().await {
                    if matches!(frame, Message::Close(_)) {
                        break;
                    }
                }
            } else if idx == 1 {
                // Server signals transient `unavailable` -> managed loop must close old socket first then reconnect
                let _ = socket
                    .send(Message::Text("unavailable".to_owned().into()))
                    .await;
                while let Some(Ok(frame)) = socket.next().await {
                    if matches!(frame, Message::Close(_)) {
                        break;
                    }
                }
            } else {
                // Third auto-reconnected session receives `stale_lease` + JSON `Task`
                let _ = socket
                    .send(Message::Text("stale_lease".to_owned().into()))
                    .await;
                let task = WsMessage::Task {
                    operation: Default::default(),
                    namespace: ORION_V1_NAMESPACE.to_owned(),
                    version: ORION_V1_SCHEMA_VERSION,
                    worker_id: "worker-01".to_owned(),
                    environment_id: "env01".to_owned(),
                    task_id: "task-02".to_owned(),
                    attempt_id: "att-02".to_owned(),
                    lease_id: "lease-02".to_owned(),
                    targets: vec!["//smoke:ok".to_owned()],
                    source: None,
                };
                let _ = socket
                    .send(Message::Text(
                        serde_json::to_string(&task).expect("json").into(),
                    ))
                    .await;
                while let Some(Ok(frame)) = socket.next().await {
                    if matches!(frame, Message::Close(_)) {
                        break;
                    }
                }
            }
            lifecycle.lock().await.push(format!("closed-{idx}"));
        }
    })
    .await;

    let client = make_client_with_jwt_file(addr, &jwt_path);
    // Short 5ms backoff ensures a racing reconnect without io_done barrier would overlap old socket.
    let backoff = ReconnectBackoff::new(Duration::from_millis(5), Duration::from_millis(20));
    let mut managed = client.start_managed(backoff);

    // Expect: Connected #1 -> Frame(Conflict) -> close #0 -> auto backoff -> Connected #2 -> Frame(Unavailable) -> close #1 -> auto backoff -> Connected #3 -> Frame(StaleLease) -> Frame(Task)
    let mut got_conflict = false;
    let mut got_unavailable = false;
    let mut got_stale = false;
    let mut got_task = false;
    let mut connects = 0usize;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !got_task {
        let ev = tokio::time::timeout_at(deadline, managed.events.recv())
            .await
            .expect("timed out waiting for managed reconnects")
            .expect("managed stream open");
        match ev {
            ManagedWsEvent::Connected { .. } => connects += 1,
            ManagedWsEvent::Frame(IncomingFrame::ServerError(ServerErrorCode::Conflict)) => {
                got_conflict = true;
            }
            ManagedWsEvent::Frame(IncomingFrame::ServerError(ServerErrorCode::Unavailable)) => {
                got_unavailable = true;
            }
            ManagedWsEvent::Frame(IncomingFrame::ServerError(ServerErrorCode::StaleLease)) => {
                got_stale = true;
            }
            ManagedWsEvent::Frame(IncomingFrame::Message(msg))
                if matches!(*msg, WsMessage::Task { .. }) =>
            {
                got_task = true;
            }
            _ => {}
        }
    }
    managed.shutdown();

    assert_eq!(connects, 3);
    assert!(got_conflict && got_unavailable && got_stale && got_task);

    let log = lifecycle_log.lock().await;
    let pos = |label: &str| {
        log.iter()
            .position(|entry| entry == label)
            .unwrap_or_else(|| panic!("missing lifecycle event {label} in {log:?}"))
    };
    assert!(
        pos("closed-0") < pos("open-1"),
        "session 1 opened before session 0 closed: {log:?}"
    );
    assert!(
        pos("closed-1") < pos("open-2"),
        "session 2 opened before session 1 closed: {log:?}"
    );

    let ids = seen_req_ids.lock().await;
    assert_eq!(ids.len(), 3);
    assert_ne!(ids[0], ids[1]);
    assert_ne!(ids[1], ids[2]);
}

#[tokio::test]
async fn ws_deadline_closes_old_socket_and_reconnects() {
    let dir = TempDir::new().expect("tempdir");
    let jwt_path = dir.path().join("worker.jwt");
    let now = now_unix();
    // Pick exp = now + 4 with margin = 1 => exact wall-clock deadline = now + 3
    let deadline_unix = now + 3;
    let deadline_sys = UNIX_EPOCH + Duration::from_secs(u64::try_from(deadline_unix).expect("u64"));
    let tok1 = sign_runner_jwt(
        "worker-01",
        "env01",
        now - 5,
        deadline_unix + 1,
        "jti-short",
    );
    let tok2 = sign_runner_jwt("worker-01", "env01", now, now + 300, "jti-fresh");
    fs::write(&jwt_path, &tok1).expect("write tok1");

    let seen_tokens = Arc::new(Mutex::new(Vec::<String>::new()));
    let first_closed_at = Arc::new(Mutex::new(None::<SystemTime>));
    let first_closed_notify = Arc::new(tokio::sync::Notify::new());
    let second_ack_notify = Arc::new(tokio::sync::Notify::new());
    let seen_clone = Arc::clone(&seen_tokens);
    let closed_at_clone = Arc::clone(&first_closed_at);
    let notify_clone = Arc::clone(&first_closed_notify);
    let ack2_clone = Arc::clone(&second_ack_notify);

    let addr = spawn_ws_server(move |stream: TcpStream| {
        let seen = Arc::clone(&seen_clone);
        let closed_at = Arc::clone(&closed_at_clone);
        let notify = Arc::clone(&notify_clone);
        let ack2 = Arc::clone(&ack2_clone);
        async move {
            let Some((auth, _req_id, mut socket)) =
                accept_with_captured_headers(stream, None).await
            else {
                return;
            };
            let token = auth.strip_prefix("Bearer ").unwrap_or("").to_owned();
            let conn_idx = {
                let mut guard = seen.lock().await;
                guard.push(token);
                guard.len()
            };
            let _ = socket.next().await; // Register
            if conn_idx == 1 {
                // Flood 600 frames to saturate managed.events (256) before renewal_deadline.
                for _ in 0..600 {
                    if socket
                        .send(Message::Text("stale_lease".to_owned().into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }
            while let Some(Ok(msg)) = socket.next().await {
                match msg {
                    Message::Text(txt) if conn_idx == 2 => {
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt)
                            && matches!(decode_ws_message(&val), Ok(WsMessage::Ack { .. }))
                        {
                            ack2.notify_one();
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            if conn_idx == 1 {
                *closed_at.lock().await = Some(SystemTime::now());
                notify.notify_one();
            }
        }
    })
    .await;

    let client = make_client_with_jwt_file(addr, &jwt_path).with_renewal_margin_secs(1);
    let backoff = ReconnectBackoff::new(Duration::from_millis(10), Duration::from_millis(40));
    let mut managed = client.start_managed(backoff);

    // Pull only the initial Connected event so we hold session #1's outbound handle; then leave
    // managed.events completely undrained so its 256-slot buffer saturates before deadline_unix.
    let outbound1 = match tokio::time::timeout(Duration::from_secs(2), managed.events.recv())
        .await
        .expect("connect 1 timeout")
        .expect("managed stream open")
    {
        ManagedWsEvent::Connected { outbound, .. } => outbound,
        other => panic!("expected Connected event, got {other:?}"),
    };
    let gen1 = managed
        .current_session()
        .expect("session 1 active")
        .generation;

    // Deterministically verify managed.events reached full capacity (256) strictly BEFORE renewal_deadline.
    let fill_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while managed.events.len() < 256 {
        assert!(
            tokio::time::Instant::now() < fill_deadline,
            "managed.events failed to saturate to 256 (len={})",
            managed.events.len()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(managed.events.len(), 256);
    assert!(
        SystemTime::now() < deadline_sys,
        "managed.events must saturate strictly before renewal_deadline"
    );

    // Rotate JWT file before deadline fires while managed.events stays 100% full!
    let tmp_path = dir.path().join("worker.jwt.new");
    fs::write(&tmp_path, &tok2).expect("write tok2");
    fs::rename(&tmp_path, &jwt_path).expect("rename tok2");

    // Wait for server to observe old socket close; strictly prove close is >= deadline and lag <= 100ms.
    tokio::time::timeout(Duration::from_secs(5), first_closed_notify.notified())
        .await
        .expect("old socket closed at renewal deadline");

    let closed_sys = first_closed_at
        .lock()
        .await
        .expect("recorded close wall-clock");
    assert!(
        closed_sys >= deadline_sys,
        "old socket closed earlier than renewal_deadline: closed={closed_sys:?} deadline={deadline_sys:?}"
    );
    let lag = closed_sys
        .duration_since(deadline_sys)
        .expect("closed_sys >= deadline_sys");
    assert!(
        lag <= Duration::from_millis(100),
        "old socket closed too late after wall-clock renewal_deadline: {lag:?}"
    );
    assert!(
        outbound1.is_fenced(),
        "outbound frames must be fenced at renewal_deadline"
    );

    // Business frame send on fenced handle fails immediately
    let ack = WsMessage::Ack {
        namespace: ORION_V1_NAMESPACE.to_owned(),
        version: ORION_V1_SCHEMA_VERSION,
        worker_id: "worker-01".to_owned(),
        task_id: "t1".to_owned(),
        attempt_id: "a1".to_owned(),
        lease_id: "l1".to_owned(),
        accepted: true,
    };
    assert!(matches!(
        outbound1.send_message(ack.clone()).await,
        Err(WsError::FencedForRenewal)
    ));

    // Even with managed.events still 100% full at 256, caller can obtain session #2's live outbound handle
    // via the non-droppable session watch and send business frames on the reconnected socket!
    assert_eq!(managed.events.len(), 256);
    let session2 =
        tokio::time::timeout(Duration::from_secs(3), managed.wait_for_session_after(gen1))
            .await
            .expect("timed out waiting for reconnected session handle")
            .expect("reconnected session active");
    assert!(!session2.outbound.is_fenced());
    assert!(session2.credential_exp >= now + 300);
    session2
        .outbound
        .send_message(ack)
        .await
        .expect("send Ack on reconnected session while managed.events is still full");
    tokio::time::timeout(Duration::from_secs(2), second_ack_notify.notified())
        .await
        .expect("server received Ack on reconnected session 2");

    managed.shutdown();

    let tokens = seen_tokens.lock().await;
    assert_eq!(tokens.len(), 2);
    assert_eq!(tokens[0], tok1);
    assert_eq!(tokens[1], tok2);
}

#[tokio::test]
async fn ws_full_managed_queue_reconnects_on_server_error_and_exposes_new_handle() {
    let dir = TempDir::new().expect("tempdir");
    let jwt_path = dir.path().join("worker.jwt");
    let now = now_unix();
    // Long expiry proves reconnect is driven immediately by `unavailable`, NOT by renewal_deadline!
    fs::write(
        &jwt_path,
        sign_runner_jwt("worker-01", "env01", now, now + 300, "jti-full-err"),
    )
    .expect("write jwt");

    let stage2_flood = Arc::new(tokio::sync::Notify::new());
    let send_unavailable = Arc::new(tokio::sync::Notify::new());
    let flooded_all_tasks = Arc::new(tokio::sync::Notify::new());
    let first_closed = Arc::new(tokio::sync::Notify::new());
    let second_ack = Arc::new(tokio::sync::Notify::new());
    let conn_count = Arc::new(AtomicUsize::new(0));

    let stage2_c = Arc::clone(&stage2_flood);
    let send_unavail_c = Arc::clone(&send_unavailable);
    let flooded_c = Arc::clone(&flooded_all_tasks);
    let first_closed_c = Arc::clone(&first_closed);
    let second_ack_c = Arc::clone(&second_ack);
    let count_c = Arc::clone(&conn_count);

    let addr = spawn_ws_server(move |stream: TcpStream| {
        let stage2 = Arc::clone(&stage2_c);
        let send_unavail = Arc::clone(&send_unavail_c);
        let flooded = Arc::clone(&flooded_c);
        let first_done = Arc::clone(&first_closed_c);
        let ack2 = Arc::clone(&second_ack_c);
        let cnt = Arc::clone(&count_c);
        async move {
            let Some((_, _, mut socket)) = accept_with_captured_headers(stream, None).await else {
                return;
            };
            let idx = cnt.fetch_add(1, Ordering::SeqCst);
            let _ = socket.next().await; // Register
            if idx == 0 {
                let make_task = |i: usize| {
                    serde_json::to_string(&WsMessage::Task {
                        operation: Default::default(),
                        namespace: ORION_V1_NAMESPACE.to_owned(),
                        version: ORION_V1_SCHEMA_VERSION,
                        worker_id: "worker-01".to_owned(),
                        environment_id: "env01".to_owned(),
                        task_id: format!("task-{i}"),
                        attempt_id: format!("att-{i}"),
                        lease_id: format!("lease-{i}"),
                        targets: vec!["//smoke:ok".to_owned()],
                        source: None,
                    })
                    .expect("json")
                };
                // Stage 1: fill `managed.events` (256) first so `start_managed` drains `session.events`.
                for i in 0..256usize {
                    socket
                        .send(Message::Text(make_task(i).into()))
                        .await
                        .expect("stage 1 Task frames must send without disconnect");
                }
                stage2.notified().await;
                // Stage 2: send 257 more valid `WsMessage::Task` frames to saturate `session.events` (256)
                // plus either `start_managed`'s in-flight `event_tx.send` or `pending_event` — zero early overflow!
                for i in 256..513usize {
                    socket
                        .send(Message::Text(make_task(i).into()))
                        .await
                        .expect("stage 2 Task frames must send without early disconnect");
                }
                flooded.notify_one();
                // Wait until test confirms connection #1 is still open and managed.events == 256,
                // then send `unavailable` while BOTH queues remain 100% full of valid WsMessage frames.
                send_unavail.notified().await;
                socket
                    .send(Message::Text("unavailable".to_owned().into()))
                    .await
                    .expect("unavailable frame must send on still-open connection 1");
                while let Some(Ok(frame)) = socket.next().await {
                    if matches!(frame, Message::Close(_)) {
                        break;
                    }
                }
                first_done.notify_one();
            } else {
                while let Some(Ok(frame)) = socket.next().await {
                    match frame {
                        Message::Text(txt) => {
                            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt)
                                && matches!(decode_ws_message(&val), Ok(WsMessage::Ack { .. }))
                            {
                                ack2.notify_one();
                            }
                        }
                        Message::Close(_) => break,
                        _ => {}
                    }
                }
            }
        }
    })
    .await;

    let client = make_client_with_jwt_file(addr, &jwt_path);
    let backoff = ReconnectBackoff::new(Duration::from_millis(10), Duration::from_millis(30));
    let mut managed = client.start_managed(backoff);

    // Consume only initial Connected event, leaving managed.events undrained.
    let _ = tokio::time::timeout(Duration::from_secs(2), managed.events.recv())
        .await
        .expect("connect 1 timeout")
        .expect("stream open");
    let gen1 = managed
        .current_session()
        .expect("session 1 active")
        .generation;

    let fill_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while managed.events.len() < 256 {
        assert!(
            tokio::time::Instant::now() < fill_deadline,
            "managed.events failed to saturate (len={})",
            managed.events.len()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(managed.events.len(), 256);

    // Now saturate `session.events` (256) with 257 more valid `WsMessage::Task` frames.
    stage2_flood.notify_one();
    tokio::time::timeout(Duration::from_secs(2), flooded_all_tasks.notified())
        .await
        .expect("server finished sending all 513 valid Task messages");
    // Give I/O loop a brief beat to read & buffer all 257 stage-2 Task frames and prove no early disconnect occurs.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(managed.events.len(), 256);
    assert_eq!(
        conn_count.load(Ordering::SeqCst),
        1,
        "connection 1 must still be open before sending unavailable"
    );

    // Trigger `unavailable` while BOTH managed.events (256) and session.events (256)
    // are 100% full of valid `WsMessage::Task` frames and remain completely undrained.
    send_unavailable.notify_one();

    // Old socket must close immediately and managed loop must expose session #2's live outbound handle.
    tokio::time::timeout(Duration::from_secs(2), first_closed.notified())
        .await
        .expect("old socket closed promptly after unavailable despite full managed queue");

    let session2 =
        tokio::time::timeout(Duration::from_secs(2), managed.wait_for_session_after(gen1))
            .await
            .expect("reconnected session available despite full managed queue")
            .expect("session 2 active");
    assert_eq!(managed.events.len(), 256);
    assert!(!session2.outbound.is_fenced());

    let ack = WsMessage::Ack {
        namespace: ORION_V1_NAMESPACE.to_owned(),
        version: ORION_V1_SCHEMA_VERSION,
        worker_id: "worker-01".to_owned(),
        task_id: "t2".to_owned(),
        attempt_id: "a2".to_owned(),
        lease_id: "l2".to_owned(),
        accepted: true,
    };
    session2
        .outbound
        .send_message(ack)
        .await
        .expect("send Ack on reconnected session 2");
    tokio::time::timeout(Duration::from_secs(2), second_ack.notified())
        .await
        .expect("server received Ack on reconnected session 2");

    managed.shutdown();
}

#[tokio::test]
async fn ws_sends_periodic_heartbeats_and_responds_to_protocol_ping() {
    let dir = TempDir::new().expect("tempdir");
    let jwt_path = dir.path().join("worker.jwt");
    let now = now_unix();
    fs::write(
        &jwt_path,
        sign_runner_jwt("worker-01", "env01", now, now + 300, "jti-hb"),
    )
    .expect("write jwt");

    let got_pong = Arc::new(tokio::sync::Notify::new());
    let got_hb = Arc::new(tokio::sync::Notify::new());
    let pong_c = Arc::clone(&got_pong);
    let hb_c = Arc::clone(&got_hb);

    let addr = spawn_ws_server(move |stream: TcpStream| {
        let pong = Arc::clone(&pong_c);
        let hb = Arc::clone(&hb_c);
        async move {
            let Some((_, _, mut socket)) = accept_with_captured_headers(stream, None).await else {
                return;
            };
            let _ = socket.next().await; // Register
            let _ = socket
                .send(Message::Ping(b"ping-payload".to_vec().into()))
                .await;
            while let Some(Ok(msg)) = socket.next().await {
                match msg {
                    Message::Pong(p) if p.as_ref() == b"ping-payload" => {
                        pong.notify_one();
                    }
                    Message::Text(txt) => {
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt)
                            && matches!(decode_ws_message(&val), Ok(WsMessage::Heartbeat { .. }))
                        {
                            hb.notify_one();
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        }
    })
    .await;

    let client = make_client_with_jwt_file(addr, &jwt_path)
        .with_heartbeat_interval(Duration::from_millis(50));
    let session = client.connect_once().await.expect("connect");

    tokio::time::timeout(Duration::from_secs(2), got_pong.notified())
        .await
        .expect("received protocol Pong");
    tokio::time::timeout(Duration::from_secs(2), got_hb.notified())
        .await
        .expect("received periodic Heartbeat");

    session.close();
}

#[tokio::test]
async fn ws_http_401_and_invalid_jwt_reload_credential_and_reconnect() {
    let dir = TempDir::new().expect("tempdir");
    let jwt_path = dir.path().join("worker.jwt");
    let now = now_unix();
    let tok_old = sign_runner_jwt("worker-01", "env01", now, now + 300, "jti-old");
    let tok_new = sign_runner_jwt("worker-01", "env01", now, now + 600, "jti-new");
    fs::write(&jwt_path, &tok_old).expect("write old jwt");

    let jwt_path_server = jwt_path.clone();
    let tok_new_server = tok_new.clone();
    let seen_tokens = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_c = Arc::clone(&seen_tokens);
    let count = Arc::new(AtomicUsize::new(0));
    let count_c = Arc::clone(&count);

    let addr = spawn_ws_server(move |stream: TcpStream| {
        let cnt = Arc::clone(&count_c);
        let seen = Arc::clone(&seen_c);
        let jpath = jwt_path_server.clone();
        let tnew = tok_new_server.clone();
        async move {
            let n = cnt.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                // Attempt 0: HTTP 401 -> managed loop retries with backoff
                let _ = accept_with_captured_headers(stream, Some(StatusCode::UNAUTHORIZED)).await;
                return;
            }
            let Some((auth, _, mut socket)) = accept_with_captured_headers(stream, None).await
            else {
                return;
            };
            let tok = auth.strip_prefix("Bearer ").unwrap_or("").to_owned();
            seen.lock().await.push(tok);
            let _ = socket.next().await; // Register
            if n == 1 {
                // Rotate file before emitting `invalid_jwt`; managed loop must reload fresh JWT on reconnect!
                let tmp = jpath.with_extension("new");
                fs::write(&tmp, &tnew).expect("write rotated");
                fs::rename(&tmp, &jpath).expect("rename rotated");
                let _ = socket
                    .send(Message::Text("invalid_jwt".to_owned().into()))
                    .await;
                let _ = socket.next().await;
            } else {
                let _ = socket
                    .send(Message::Text("stale_lease".to_owned().into()))
                    .await;
                let _ = socket.next().await;
            }
        }
    })
    .await;

    let client = make_client_with_jwt_file(addr, &jwt_path);
    let backoff = ReconnectBackoff::new(Duration::from_millis(10), Duration::from_millis(40));
    let mut managed = client.start_managed(backoff);

    let mut saw_invalid_jwt = false;
    let mut saw_post_reload_frame = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !saw_post_reload_frame {
        let ev = tokio::time::timeout_at(deadline, managed.events.recv())
            .await
            .expect("timed out")
            .expect("stream");
        match ev {
            ManagedWsEvent::Frame(IncomingFrame::ServerError(ServerErrorCode::InvalidJwt)) => {
                saw_invalid_jwt = true;
            }
            ManagedWsEvent::Frame(IncomingFrame::ServerError(ServerErrorCode::StaleLease)) => {
                saw_post_reload_frame = true;
            }
            _ => {}
        }
    }
    managed.shutdown();

    assert!(saw_invalid_jwt);
    let tokens = seen_tokens.lock().await;
    assert_eq!(tokens.len(), 2);
    assert_eq!(tokens[0], tok_old);
    assert_eq!(
        tokens[1], tok_new,
        "after invalid_jwt, managed loop must reload rotated credential"
    );
}

#[test]
fn reconnect_backoff_is_bounded_exponential_with_jitter() {
    let mut bo = ReconnectBackoff::new(Duration::from_millis(100), Duration::from_secs(2));
    let d0 = bo.next_delay_with_jitter_byte(0);
    let d1 = bo.next_delay_with_jitter_byte(255);
    let d2 = bo.next_delay_with_jitter_byte(128);
    assert_eq!(d0, Duration::from_millis(100));
    assert_eq!(d1, Duration::from_millis(250));
    assert!(d2 >= Duration::from_millis(400) && d2 <= Duration::from_millis(500));

    for _ in 0..20 {
        let d = bo.next_delay_with_jitter_byte(255);
        assert!(d <= Duration::from_secs(2));
    }
    bo.reset();
    assert_eq!(
        bo.next_delay_with_jitter_byte(0),
        Duration::from_millis(100)
    );
}

#[tokio::test]
async fn ws_rejects_oversized_inbound_message_above_64kib() {
    let dir = TempDir::new().expect("tempdir");
    let jwt_path = dir.path().join("worker.jwt");
    let now = now_unix();
    fs::write(
        &jwt_path,
        sign_runner_jwt("worker-01", "env01", now, now + 300, "jti-big"),
    )
    .expect("write jwt");

    let addr = spawn_ws_server(move |stream: TcpStream| async move {
        let Some((_, _, mut socket)) = accept_with_captured_headers(stream, None).await else {
            return;
        };
        let _ = socket.next().await; // Register
        let huge = "x".repeat(70 * 1024);
        let _ = socket.send(Message::Text(huge.into())).await;
    })
    .await;

    let client = make_client_with_jwt_file(addr, &jwt_path);
    let mut session = client.connect_once().await.expect("connect");
    let ev = tokio::time::timeout(Duration::from_secs(2), session.events.recv())
        .await
        .expect("timeout")
        .expect("disconnect event");
    assert!(matches!(ev, WsSessionEvent::Disconnected { .. }));
}

#[tokio::test]
async fn wss_custom_ca_handshake_succeeds_and_rejects_untrusted_ca() {
    let dir = TempDir::new().expect("tempdir");
    let ca_key = dir.path().join("ca.key");
    let ca_crt = dir.path().join("ca.crt");
    let other_ca_key = dir.path().join("other-ca.key");
    let other_ca_crt = dir.path().join("other-ca.crt");
    let srv_key = dir.path().join("server.key");
    let srv_csr = dir.path().join("server.csr");
    let srv_crt = dir.path().join("server.crt");
    let ext_cfg = dir.path().join("ext.cnf");

    fs::write(
        &ext_cfg,
        "[v3_req]\nsubjectAltName=IP:127.0.0.1,DNS:localhost\n",
    )
    .expect("write ext");

    let run_openssl = |args: &[&str]| {
        let st = Command::new("openssl")
            .args(args)
            .status()
            .expect("invoke openssl");
        assert!(st.success(), "openssl failed: {args:?}");
    };

    run_openssl(&[
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-keyout",
        ca_key.to_str().expect("utf8"),
        "-out",
        ca_crt.to_str().expect("utf8"),
        "-days",
        "1",
        "-subj",
        "/CN=orion-test-ca",
    ]);
    run_openssl(&[
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-keyout",
        other_ca_key.to_str().expect("utf8"),
        "-out",
        other_ca_crt.to_str().expect("utf8"),
        "-days",
        "1",
        "-subj",
        "/CN=orion-other-ca",
    ]);
    run_openssl(&[
        "req",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-keyout",
        srv_key.to_str().expect("utf8"),
        "-out",
        srv_csr.to_str().expect("utf8"),
        "-subj",
        "/CN=localhost",
    ]);
    run_openssl(&[
        "x509",
        "-req",
        "-in",
        srv_csr.to_str().expect("utf8"),
        "-CA",
        ca_crt.to_str().expect("utf8"),
        "-CAkey",
        ca_key.to_str().expect("utf8"),
        "-CAcreateserial",
        "-out",
        srv_crt.to_str().expect("utf8"),
        "-days",
        "1",
        "-extfile",
        ext_cfg.to_str().expect("utf8"),
        "-extensions",
        "v3_req",
    ]);

    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(&srv_crt)
        .expect("cert iter")
        .collect::<Result<Vec<_>, _>>()
        .expect("parse certs");
    let key = PrivateKeyDer::from_pem_file(&srv_key).expect("parse key");
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls_cfg = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .expect("server config");
    let acceptor = TlsAcceptor::from(Arc::new(tls_cfg));

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acc = acceptor.clone();
            tokio::spawn(async move {
                let Ok(tls_stream) = acc.accept(stream).await else {
                    return;
                };
                let Some((_, _, mut ws)) = accept_with_captured_headers(tls_stream, None).await
                else {
                    return;
                };
                let _ = ws.next().await; // Register
                let _ = ws
                    .send(Message::Text("stale_lease".to_owned().into()))
                    .await;
                let _ = ws.close(None).await;
            });
        }
    });

    let jwt_path = dir.path().join("worker.jwt");
    let now = now_unix();
    fs::write(
        &jwt_path,
        sign_runner_jwt("worker-01", "env01", now, now + 300, "jti-tls"),
    )
    .expect("write jwt");

    // Trusted custom CA succeeds over wss://
    let env_ok = BTreeMap::from([
        (
            "ORION_WORKER_SERVER_WS_URL".to_owned(),
            format!("wss://127.0.0.1:{}/v1/workers", addr.port()),
        ),
        ("ORION_WORKER_ID".to_owned(), "worker-01".to_owned()),
        ("ORION_WORKER_ENVIRONMENT_ID".to_owned(), "env01".to_owned()),
        ("ORION_WORKER_HOSTNAME".to_owned(), "node-01".to_owned()),
        (
            "ORION_WORKER_JWT_FILE".to_owned(),
            jwt_path.display().to_string(),
        ),
        (
            "ORION_WORKER_CA_FILE".to_owned(),
            ca_crt.display().to_string(),
        ),
    ]);
    let cfg_ok = WorkerConfig::from_env_map(&env_ok).expect("cfg ok");
    let client_ok = WsClient::from_config(
        &cfg_ok,
        CredentialProvider::from_config(&cfg_ok).expect("creds"),
    )
    .expect("client ok");
    let mut sess = client_ok.connect_once().await.expect("wss connect ok");
    let ev = tokio::time::timeout(Duration::from_secs(2), sess.events.recv())
        .await
        .expect("timeout")
        .expect("ev");
    assert_eq!(
        ev,
        WsSessionEvent::Frame(IncomingFrame::ServerError(ServerErrorCode::StaleLease))
    );
    sess.close();

    // Untrusted CA fails TLS handshake
    let mut env_bad = env_ok;
    env_bad.insert(
        "ORION_WORKER_CA_FILE".to_owned(),
        other_ca_crt.display().to_string(),
    );
    let cfg_bad = WorkerConfig::from_env_map(&env_bad).expect("cfg bad");
    let client_bad = WsClient::from_config(
        &cfg_bad,
        CredentialProvider::from_config(&cfg_bad).expect("creds"),
    )
    .expect("client bad");
    assert!(matches!(
        client_bad.connect_once().await,
        Err(WsError::Handshake)
    ));
}

#[test]
fn custom_ca_loader_fails_closed_on_missing_empty_or_malformed_pem() {
    let dir = TempDir::new().expect("tempdir");
    assert!(
        orion_worker::build_client_tls_config(None)
            .expect("none uses native roots")
            .is_none()
    );
    assert!(orion_worker::build_client_tls_config(Some(&dir.path().join("missing.pem"))).is_err());

    let empty = dir.path().join("empty.pem");
    fs::write(&empty, "").expect("write empty");
    assert!(orion_worker::build_client_tls_config(Some(&empty)).is_err());

    let bad = dir.path().join("bad.pem");
    fs::write(&bad, "not a pem certificate").expect("write bad");
    assert!(orion_worker::build_client_tls_config(Some(&bad)).is_err());
}

#[tokio::test]
#[allow(clippy::result_large_err)]
async fn negotiated_refresh_requires_matching_ack_to_extend_same_session() {
    for acknowledge in [true, false] {
        let dir = TempDir::new().unwrap();
        let jwt = dir.path().join("session.jwt");
        let now = now_unix();
        let first = sign_runner_jwt("worker-01", "env01", now - 1, now + 5, "short");
        let next = sign_runner_jwt("worker-01", "env01", now, now + 120, "fresh");
        fs::write(&jwt, first).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = make_client_with_jwt_file(listener.local_addr().unwrap(), &jwt)
            .with_renewal_margin_secs(1);
        let expected = next.clone();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_hdr_async(stream, |_: &Request, mut res: Response| {
                res.headers_mut()
                    .insert("x-orion-session-refresh", "1".parse().unwrap());
                Ok(res)
            })
            .await
            .unwrap();
            let _register = socket.next().await.unwrap().unwrap();
            let text = socket.next().await.unwrap().unwrap().into_text().unwrap();
            let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(frame["type"], "credential_refresh");
            assert!(frame["token"].as_str() == Some(expected.as_str()));
            if acknowledge {
                let reply = serde_json::json!({"type":"credential_refreshed","exp":now+120});
                socket
                    .send(Message::Text(reply.to_string().into()))
                    .await
                    .unwrap();
            }
            while let Some(Ok(frame)) = socket.next().await {
                if frame.is_close() {
                    break;
                }
            }
        });
        let mut session = client.connect_once().await.unwrap();
        fs::write(&jwt, next).unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(session.is_auth_expired(), !acknowledge);
        assert_eq!(session.outbound.is_fenced(), !acknowledge);
        session.close();
        session.wait_closed().await;
        tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap();
    }
}
