use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use orion_contracts::{
    ErrorEnvelope, JwtClaims, SERVER_HTTP_JWT_POLICY, SERVER_RUNNER_JWT_POLICY, TaskCreateRequest,
    TaskCreateResponse, TaskGetResponse, TaskSourceRef, WsMessage, decode_ws_message,
};
use orion_server::AppState;
use orion_test_support::{InfraSession, encode_test_jwt};
use sqlx::PgPool;
use tokio::sync::{Mutex, OnceCell};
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
    format!("int07{prefix}{n:04}{nanos}")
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
    let state = AppState::connect(&url, session.jwt_hmac_secret())
        .await
        .expect("app state");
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

async fn post_task(
    address: SocketAddr,
    token: &str,
    request_id: &str,
    idempotency_key: &str,
    body: &str,
) -> String {
    let headers = format!(
        "content-type: application/json\r\ncontent-length: {}\r\nauthorization: Bearer {token}\r\nx-request-id: {request_id}\r\nidempotency-key: {idempotency_key}\r\n",
        body.len()
    );
    http_request(address, "POST", "/v1/tasks", &headers, body).await
}

async fn get_task(address: SocketAddr, task_id: &str, token: &str, request_id: &str) -> String {
    let headers = format!("authorization: Bearer {token}\r\nx-request-id: {request_id}\r\n");
    http_request(
        address,
        "GET",
        &format!("/v1/tasks/{task_id}"),
        &headers,
        "",
    )
    .await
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
    socket
        .send(Message::Text(
            serde_json::to_string(&register)
                .expect("register JSON")
                .into(),
        ))
        .await
        .expect("send register");
    socket
}

async fn recv_task_json(socket: &mut WsClient) -> serde_json::Value {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .expect("ws frame timeout")
            .expect("ws closed")
            .expect("ws error");
        if let Message::Text(text) = frame {
            return serde_json::from_str(&text).expect("task JSON");
        }
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn create_get_and_ws_dispatch_roundtrip_with_and_without_source() {
    let _guard = TEST_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra");
    let _pool = ensure_migrated(&session).await;
    let (address, server) = spawn_app(&session).await;

    // 1. Task WITH source binding roundtrips across POST -> GET -> WS Task.
    let env_with = unique("envwith");
    let write_token = http_token(&session, &env_with, "task.write");
    let read_token = http_token(&session, &env_with, "task.read");
    let worker_id = unique("worker");
    let r_token = runner_token(&session, &worker_id, &env_with);

    let expected_source = TaskSourceRef {
        repo_path: "/project/orion2".to_owned(),
        commit_sha: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        cl_link: Some("cl-int07-01".to_owned()),
        ref_name: Some("refs/heads/main".to_owned()),
    };
    let req_with = TaskCreateRequest {
        namespace: "orion.v1".to_owned(),
        version: 1,
        environment_id: env_with.clone(),
        targets: vec!["//app:server".to_owned()],
        source: Some(expected_source.clone()),
    };
    let create_resp = post_task(
        address,
        &write_token,
        &unique("req"),
        &unique("idem"),
        &serde_json::to_string(&req_with).expect("req json"),
    )
    .await;
    assert!(
        create_resp.starts_with("HTTP/1.1 200 OK"),
        "expected 200 OK, got: {create_resp}"
    );
    let created: TaskCreateResponse =
        serde_json::from_str(response_body(&create_resp)).expect("create dto");

    let get_resp = get_task(address, &created.task_id, &read_token, &unique("req")).await;
    assert!(
        get_resp.starts_with("HTTP/1.1 200 OK"),
        "expected 200 OK on GET, got: {get_resp}"
    );
    let get_dto: TaskGetResponse = serde_json::from_str(response_body(&get_resp)).expect("get dto");
    get_dto.validate().expect("valid get dto");
    assert_eq!(get_dto.source.as_ref(), Some(&expected_source));

    let mut ws_with = connect_and_register(address, &r_token, &worker_id, &env_with).await;
    let raw_ws_with = recv_task_json(&mut ws_with).await;
    let decoded_with = decode_ws_message(&raw_ws_with).expect("valid ws task");
    match decoded_with {
        WsMessage::Task {
            task_id, source, ..
        } => {
            assert_eq!(task_id, created.task_id);
            assert_eq!(source.as_ref(), Some(&expected_source));
        }
        other => panic!("expected WsMessage::Task, got {other:?}"),
    }
    drop(ws_with);

    // 2. Task WITHOUT source omits `"source"` key on both GET response and WS Task frame.
    let env_without = unique("envnone");
    let write_none = http_token(&session, &env_without, "task.write");
    let read_none = http_token(&session, &env_without, "task.read");
    let worker_none = unique("worker");
    let r_token_none = runner_token(&session, &worker_none, &env_without);

    let req_without = TaskCreateRequest {
        namespace: "orion.v1".to_owned(),
        version: 1,
        environment_id: env_without.clone(),
        targets: vec!["//app:lib".to_owned()],
        source: None,
    };
    let create_none_resp = post_task(
        address,
        &write_none,
        &unique("req"),
        &unique("idem"),
        &serde_json::to_string(&req_without).expect("req json"),
    )
    .await;
    assert!(
        create_none_resp.starts_with("HTTP/1.1 200 OK"),
        "expected 200 OK, got: {create_none_resp}"
    );
    let created_none: TaskCreateResponse =
        serde_json::from_str(response_body(&create_none_resp)).expect("create dto");

    let get_none_resp = get_task(address, &created_none.task_id, &read_none, &unique("req")).await;
    assert!(
        get_none_resp.starts_with("HTTP/1.1 200 OK"),
        "expected 200 OK on GET, got: {get_none_resp}"
    );
    let raw_get_none: serde_json::Value =
        serde_json::from_str(response_body(&get_none_resp)).expect("raw get json");
    assert!(
        raw_get_none.get("source").is_none(),
        "GET response must omit `source` key when None: {raw_get_none}"
    );
    let get_none_dto: TaskGetResponse =
        serde_json::from_value(raw_get_none).expect("parse get none");
    assert!(get_none_dto.source.is_none());

    let mut ws_none =
        connect_and_register(address, &r_token_none, &worker_none, &env_without).await;
    let raw_ws_none = recv_task_json(&mut ws_none).await;
    assert!(
        raw_ws_none.get("source").is_none(),
        "WS Task frame must omit `source` key when None: {raw_ws_none}"
    );
    let decoded_none = decode_ws_message(&raw_ws_none).expect("valid ws task none");
    match decoded_none {
        WsMessage::Task {
            task_id, source, ..
        } => {
            assert_eq!(task_id, created_none.task_id);
            assert!(source.is_none());
        }
        other => panic!("expected WsMessage::Task, got {other:?}"),
    }

    server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn create_task_rejects_invalid_source_with_400_and_zero_db_rows() {
    let _guard = TEST_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra");
    let pool = ensure_migrated(&session).await;
    let (address, server) = spawn_app(&session).await;

    let env = unique("envbad");
    let write_token = http_token(&session, &env, "task.write");

    let invalid_bodies = [
        // Missing leading slash in repo_path
        serde_json::json!({
            "namespace": "orion.v1",
            "version": 1,
            "environment_id": env,
            "targets": ["//app:server"],
            "source": {
                "repo_path": "project/orion2",
                "commit_sha": "0123456789abcdef0123456789abcdef01234567"
            }
        }),
        // Uppercase / short commit_sha
        serde_json::json!({
            "namespace": "orion.v1",
            "version": 1,
            "environment_id": env,
            "targets": ["//app:server"],
            "source": {
                "repo_path": "/project/orion2",
                "commit_sha": "0123456789ABCDEF"
            }
        }),
        // Whitespace in ref_name
        serde_json::json!({
            "namespace": "orion.v1",
            "version": 1,
            "environment_id": env,
            "targets": ["//app:server"],
            "source": {
                "repo_path": "/project/orion2",
                "commit_sha": "0123456789abcdef0123456789abcdef01234567",
                "ref_name": "refs/heads/bad branch"
            }
        }),
        // Unknown field inside source (deny_unknown_fields)
        serde_json::json!({
            "namespace": "orion.v1",
            "version": 1,
            "environment_id": env,
            "targets": ["//app:server"],
            "source": {
                "repo_path": "/project/orion2",
                "commit_sha": "0123456789abcdef0123456789abcdef01234567",
                "extra": "forbidden"
            }
        }),
    ];

    for body in invalid_bodies {
        let resp = post_task(
            address,
            &write_token,
            &unique("req"),
            &unique("idem"),
            &body.to_string(),
        )
        .await;
        assert!(
            resp.starts_with("HTTP/1.1 400 Bad Request"),
            "expected 400 Bad Request, got: {resp}"
        );
        let env_err: ErrorEnvelope =
            serde_json::from_str(response_body(&resp)).expect("error envelope");
        assert_eq!(env_err.code(), ErrorEnvelope::INVALID_REQUEST);
    }

    let persisted_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tasks WHERE environment_id = $1")
            .bind(&env)
            .fetch_one(&pool)
            .await
            .expect("task count");
    assert_eq!(
        persisted_count, 0,
        "invalid source requests must never write rows to tasks"
    );

    server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn create_task_idempotency_conflict_on_mismatched_source_returns_409() {
    let _guard = TEST_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra");
    let pool = ensure_migrated(&session).await;
    let (address, server) = spawn_app(&session).await;

    let env = unique("envidem");
    let write_token = http_token(&session, &env, "task.write");
    let read_token = http_token(&session, &env, "task.read");
    let idem_key = unique("idem");

    let source_a = TaskSourceRef {
        repo_path: "/project/orion2".to_owned(),
        commit_sha: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
        cl_link: Some("cl-01".to_owned()),
        ref_name: Some("refs/heads/main".to_owned()),
    };
    let req_a = TaskCreateRequest {
        namespace: "orion.v1".to_owned(),
        version: 1,
        environment_id: env.clone(),
        targets: vec!["//app:server".to_owned()],
        source: Some(source_a.clone()),
    };

    // First create succeeds.
    let first_resp = post_task(
        address,
        &write_token,
        &unique("req"),
        &idem_key,
        &serde_json::to_string(&req_a).expect("req a"),
    )
    .await;
    assert!(first_resp.starts_with("HTTP/1.1 200 OK"), "{first_resp}");
    let first: TaskCreateResponse =
        serde_json::from_str(response_body(&first_resp)).expect("first dto");

    // Exact replay with same Idempotency-Key + same source returns same task_id.
    let replay_resp = post_task(
        address,
        &write_token,
        &unique("req"),
        &idem_key,
        &serde_json::to_string(&req_a).expect("req a replay"),
    )
    .await;
    assert!(replay_resp.starts_with("HTTP/1.1 200 OK"), "{replay_resp}");
    let replay: TaskCreateResponse =
        serde_json::from_str(response_body(&replay_resp)).expect("replay dto");
    assert_eq!(replay.task_id, first.task_id);
    assert_eq!(replay.attempt_id, first.attempt_id);

    // Same Idempotency-Key with different commit_sha returns 409 conflict.
    let mut req_diff = req_a.clone();
    req_diff.source = Some(TaskSourceRef {
        repo_path: "/project/orion2".to_owned(),
        commit_sha: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned(),
        cl_link: Some("cl-01".to_owned()),
        ref_name: Some("refs/heads/main".to_owned()),
    });
    let conflict_diff_resp = post_task(
        address,
        &write_token,
        &unique("req"),
        &idem_key,
        &serde_json::to_string(&req_diff).expect("req diff"),
    )
    .await;
    assert!(
        conflict_diff_resp.starts_with("HTTP/1.1 409 Conflict"),
        "expected 409 Conflict, got: {conflict_diff_resp}"
    );
    let err_diff: ErrorEnvelope =
        serde_json::from_str(response_body(&conflict_diff_resp)).expect("err diff");
    assert_eq!(err_diff.code(), ErrorEnvelope::CONFLICT);

    // Same Idempotency-Key with source omitted (None) also returns 409 conflict.
    let mut req_none = req_a;
    req_none.source = None;
    let conflict_none_resp = post_task(
        address,
        &write_token,
        &unique("req"),
        &idem_key,
        &serde_json::to_string(&req_none).expect("req none"),
    )
    .await;
    assert!(
        conflict_none_resp.starts_with("HTTP/1.1 409 Conflict"),
        "expected 409 Conflict for None vs Some, got: {conflict_none_resp}"
    );
    let err_none: ErrorEnvelope =
        serde_json::from_str(response_body(&conflict_none_resp)).expect("err none");
    assert_eq!(err_none.code(), ErrorEnvelope::CONFLICT);

    // DB must still contain exactly 1 task with the original source_a.
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks WHERE environment_id = $1")
        .bind(&env)
        .fetch_one(&pool)
        .await
        .expect("task count");
    assert_eq!(count, 1);

    let get_resp = get_task(address, &first.task_id, &read_token, &unique("req")).await;
    assert!(get_resp.starts_with("HTTP/1.1 200 OK"), "{get_resp}");
    let fetched: TaskGetResponse = serde_json::from_str(response_body(&get_resp)).expect("get dto");
    assert_eq!(fetched.source, Some(source_a));

    server.abort();
}
