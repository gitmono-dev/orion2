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
        head_revision: Some(1),
    };
    let req_with = TaskCreateRequest {
        operation: Default::default(),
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
        operation: Default::default(),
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
        head_revision: Some(1),
    };
    let req_a = TaskCreateRequest {
        operation: Default::default(),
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
        head_revision: Some(1),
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

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn clb04_post_tasks_head_revision_validation_watermark_cancel_and_outbox() {
    let _guard = TEST_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra");
    let pool = ensure_migrated(&session).await;
    let (address, server) = spawn_app(&session).await;

    let env = unique("envwm");
    let cl_link = unique("clwm");
    let worker_id = unique("workerwm");
    let write_token = http_token(&session, &env, "task.write");
    let read_token = http_token(&session, &env, "task.read");
    let r_token = runner_token(&session, &worker_id, &env);
    let sha_a = "1111111111111111111111111111111111111111";
    let sha_b = "2222222222222222222222222222222222222222";

    // 1. Contract validation: cl_link without head_revision, head_revision <= 0,
    //    and head_revision without cl_link all return 400 invalid_request.
    for bad_source in [
        TaskSourceRef {
            repo_path: "/project/orion2".to_owned(),
            commit_sha: sha_a.to_owned(),
            cl_link: Some(cl_link.clone()),
            ref_name: Some(format!("refs/cl/{cl_link}")),
            head_revision: None,
        },
        TaskSourceRef {
            repo_path: "/project/orion2".to_owned(),
            commit_sha: sha_a.to_owned(),
            cl_link: Some(cl_link.clone()),
            ref_name: Some(format!("refs/cl/{cl_link}")),
            head_revision: Some(0),
        },
        TaskSourceRef {
            repo_path: "/project/orion2".to_owned(),
            commit_sha: sha_a.to_owned(),
            cl_link: None,
            ref_name: Some("refs/heads/main".to_owned()),
            head_revision: Some(1),
        },
    ] {
        let req = TaskCreateRequest {
            operation: Default::default(),
            namespace: "orion.v1".to_owned(),
            version: 1,
            environment_id: env.clone(),
            targets: vec!["//app:server".to_owned()],
            source: Some(bad_source),
        };
        let resp = post_task(
            address,
            &write_token,
            &unique("req"),
            &unique("idem"),
            &serde_json::to_string(&req).expect("req json"),
        )
        .await;
        assert!(
            resp.starts_with("HTTP/1.1 400 Bad Request"),
            "expected 400 Bad Request, got: {resp}"
        );
        let err: ErrorEnvelope = serde_json::from_str(response_body(&resp)).expect("err dto");
        assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
    }

    // 2. Connect a live WS worker and submit manual CL trigger at rev = 1 BEFORE any webhook.
    let mut ws = connect_and_register(address, &r_token, &worker_id, &env).await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    let rev1_source = TaskSourceRef {
        repo_path: "/project/orion2".to_owned(),
        commit_sha: sha_a.to_owned(),
        cl_link: Some(cl_link.clone()),
        ref_name: Some(format!("refs/cl/{cl_link}")),
        head_revision: Some(1),
    };
    let rev1_req = TaskCreateRequest {
        operation: Default::default(),
        namespace: "orion.v1".to_owned(),
        version: 1,
        environment_id: env.clone(),
        targets: vec!["//app:server".to_owned()],
        source: Some(rev1_source.clone()),
    };
    let rev1_resp = post_task(
        address,
        &write_token,
        &unique("req"),
        &unique("idem"),
        &serde_json::to_string(&rev1_req).expect("rev1 json"),
    )
    .await;
    assert!(rev1_resp.starts_with("HTTP/1.1 200 OK"), "{rev1_resp}");
    let rev1_created: TaskCreateResponse =
        serde_json::from_str(response_body(&rev1_resp)).expect("rev1 dto");

    // Verify watermark initialized to (1, sha_a) and ci_callback_outbox(pending, head_revision=1) enqueued.
    let wm1: (i64, String) = sqlx::query_as(
        "SELECT accepted_head_revision, head_commit_sha
         FROM cl_head_watermarks
         WHERE environment_id = $1 AND cl_link = $2",
    )
    .bind(&env)
    .bind(&cl_link)
    .fetch_one(&pool)
    .await
    .expect("watermark rev1");
    assert_eq!(wm1, (1, sha_a.to_owned()));

    let outbox_rev1: Vec<(String, i64, String)> = sqlx::query_as(
        "SELECT status, head_revision, commit_sha
         FROM ci_callback_outbox
         WHERE environment_id = $1 AND task_id = $2
         ORDER BY id ASC",
    )
    .bind(&env)
    .bind(&rev1_created.task_id)
    .fetch_all(&pool)
    .await
    .expect("outbox rev1");
    assert_eq!(
        outbox_rev1,
        vec![("pending".to_owned(), 1, sha_a.to_owned())]
    );

    // Worker receives WsMessage::Task for rev 1 (carrying head_revision = Some(1)) and acks it.
    let task_frame = recv_task_json(&mut ws).await;
    let task_msg = decode_ws_message(&task_frame).expect("decode ws task");
    let rev1_lease_id = match task_msg {
        WsMessage::Task {
            task_id,
            attempt_id,
            lease_id,
            source,
            ..
        } => {
            assert_eq!(task_id, rev1_created.task_id);
            assert_eq!(attempt_id, rev1_created.attempt_id);
            assert_eq!(source, Some(rev1_source));
            lease_id
        }
        other => panic!("expected WsMessage::Task, got {other:?}"),
    };
    let ack = WsMessage::Ack {
        namespace: "orion.v1".to_owned(),
        version: 1,
        worker_id: worker_id.clone(),
        task_id: rev1_created.task_id.clone(),
        attempt_id: rev1_created.attempt_id.clone(),
        lease_id: rev1_lease_id.clone(),
        accepted: true,
    };
    ws.send(Message::Text(
        serde_json::to_string(&ack).expect("ack json").into(),
    ))
    .await
    .expect("send ack");
    tokio::time::sleep(Duration::from_millis(100)).await;

    // 3. Submit higher head_revision = 2 -> advances watermark, atomically cancels rev 1 task,
    //    pushes post-commit WS Cancel frame with rev 1's task/attempt/lease, and enqueues rev 2 pending outbox.
    let rev2_source = TaskSourceRef {
        repo_path: "/project/orion2".to_owned(),
        commit_sha: sha_b.to_owned(),
        cl_link: Some(cl_link.clone()),
        ref_name: Some(format!("refs/cl/{cl_link}")),
        head_revision: Some(2),
    };
    let rev2_req = TaskCreateRequest {
        operation: Default::default(),
        namespace: "orion.v1".to_owned(),
        version: 1,
        environment_id: env.clone(),
        targets: vec!["//app:server".to_owned()],
        source: Some(rev2_source.clone()),
    };
    let rev2_resp = post_task(
        address,
        &write_token,
        &unique("req"),
        &unique("idem"),
        &serde_json::to_string(&rev2_req).expect("rev2 json"),
    )
    .await;
    assert!(rev2_resp.starts_with("HTTP/1.1 200 OK"), "{rev2_resp}");
    let rev2_created: TaskCreateResponse =
        serde_json::from_str(response_body(&rev2_resp)).expect("rev2 dto");

    // Live worker must receive WsMessage::Cancel for rev 1 before/alongside rev 2 dispatch!
    let mut saw_cancel = false;
    for _ in 0..4 {
        let frame = recv_task_json(&mut ws).await;
        match decode_ws_message(&frame).expect("decode ws msg") {
            WsMessage::Cancel {
                task_id,
                attempt_id,
                lease_id,
                ..
            } => {
                assert_eq!(task_id, rev1_created.task_id);
                assert_eq!(attempt_id, rev1_created.attempt_id);
                assert_eq!(lease_id, rev1_lease_id);
                saw_cancel = true;
                break;
            }
            WsMessage::Task { .. } => continue,
            other => panic!("unexpected ws message: {other:?}"),
        }
    }
    assert!(
        saw_cancel,
        "expected live WS Cancel frame for superseded rev 1 task"
    );

    // Verify rev 1 task is cancelled and rev 2 outbox carries exact head_revision = 2.
    let rev1_get = get_task(address, &rev1_created.task_id, &read_token, &unique("req")).await;
    assert!(rev1_get.starts_with("HTTP/1.1 200 OK"), "{rev1_get}");
    let rev1_fetched: TaskGetResponse =
        serde_json::from_str(response_body(&rev1_get)).expect("rev1 get dto");
    assert_eq!(rev1_fetched.status, "cancelled");

    let rev2_get = get_task(address, &rev2_created.task_id, &read_token, &unique("req")).await;
    assert!(rev2_get.starts_with("HTTP/1.1 200 OK"), "{rev2_get}");
    let rev2_fetched: TaskGetResponse =
        serde_json::from_str(response_body(&rev2_get)).expect("rev2 get dto");
    assert_eq!(rev2_fetched.source, Some(rev2_source));

    let outbox_rev2: Vec<(String, i64, String)> = sqlx::query_as(
        "SELECT status, head_revision, commit_sha
         FROM ci_callback_outbox
         WHERE environment_id = $1 AND task_id = $2
         ORDER BY id ASC",
    )
    .bind(&env)
    .bind(&rev2_created.task_id)
    .fetch_all(&pool)
    .await
    .expect("outbox rev2");
    assert_eq!(outbox_rev2[0], ("pending".to_owned(), 2, sha_b.to_owned()));

    // 4. Stale manual trigger at head_revision = 1 returns 409 stale_head_revision with zero new task
    //    and leaves rev 2 task active.
    let stale_resp = post_task(
        address,
        &write_token,
        &unique("req"),
        &unique("idem"),
        &serde_json::to_string(&rev1_req).expect("stale req json"),
    )
    .await;
    assert!(
        stale_resp.starts_with("HTTP/1.1 409 Conflict"),
        "expected 409 Conflict for stale head_revision, got: {stale_resp}"
    );
    let stale_err: ErrorEnvelope =
        serde_json::from_str(response_body(&stale_resp)).expect("stale err dto");
    assert_eq!(stale_err.code(), ErrorEnvelope::STALE_HEAD_REVISION);

    // 5. Same head_revision = 2 with mismatched commit_sha returns 409 conflict.
    let mut mismatch_req = rev2_req.clone();
    mismatch_req.source.as_mut().expect("source").commit_sha = sha_a.to_owned();
    let mismatch_resp = post_task(
        address,
        &write_token,
        &unique("req"),
        &unique("idem"),
        &serde_json::to_string(&mismatch_req).expect("mismatch req json"),
    )
    .await;
    assert!(
        mismatch_resp.starts_with("HTTP/1.1 409 Conflict"),
        "expected 409 Conflict for commit mismatch, got: {mismatch_resp}"
    );
    let mismatch_err: ErrorEnvelope =
        serde_json::from_str(response_body(&mismatch_resp)).expect("mismatch err dto");
    assert_eq!(mismatch_err.code(), ErrorEnvelope::CONFLICT);

    let total_tasks: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tasks WHERE environment_id = $1")
            .bind(&env)
            .fetch_one(&pool)
            .await
            .expect("total tasks");
    assert_eq!(
        total_tasks, 2,
        "stale and mismatched triggers must not create extra tasks"
    );
    let rev2_status_after_stale: String =
        sqlx::query_scalar("SELECT status FROM tasks WHERE environment_id = $1 AND task_id = $2")
            .bind(&env)
            .bind(&rev2_created.task_id)
            .fetch_one(&pool)
            .await
            .expect("rev2 status after stale");
    assert!(
        matches!(rev2_status_after_stale.as_str(), "accepted" | "running"),
        "rev 2 task must remain active after stale rev 1 rejection, got {rev2_status_after_stale}"
    );

    let _ = ws.close(None).await;
    server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn clb04_concurrent_stale_manual_trigger_race_and_upgraded_v3_dispatch() {
    use std::sync::Arc;
    use tokio::sync::Barrier;

    let _guard = TEST_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra");
    let pool = ensure_migrated(&session).await;
    let (address, server) = spawn_app(&session).await;

    let sha_a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let sha_b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    // 1. Upgraded historical v3 CL row (`cl_head_revision = NULL`) must remain readable via GET
    //    and dispatchable over WS `WsMessage::Task` without worker decoder protocol error.
    let env_v3 = unique("envv3");
    let worker_v3 = unique("wrkv3");
    let read_v3 = http_token(&session, &env_v3, "task.read");
    let runner_v3 = runner_token(&session, &worker_v3, &env_v3);
    let legacy_task_id = unique("taskv3");
    let legacy_attempt_id = unique("attv3");
    sqlx::query("INSERT INTO environments (environment_id, created_at) VALUES ($1, now())")
        .bind(&env_v3)
        .execute(&pool)
        .await
        .expect("env v3");
    sqlx::query(
        "INSERT INTO tasks (
            task_id, environment_id, idempotency_namespace, idempotency_key,
            status, request_targets, repo_path, commit_sha, cl_link, ref_name,
            cl_head_revision, created_at, updated_at
         ) VALUES (
            $1, $2, 'create_task', $3,
            'accepted', '[\"//app:legacy\"]'::jsonb, '/project/orion2', $4, 'cl-v3-upgrade',
            'refs/cl/cl-v3-upgrade', NULL, now(), now()
         )",
    )
    .bind(&legacy_task_id)
    .bind(&env_v3)
    .bind(unique("idem"))
    .bind(sha_a)
    .execute(&pool)
    .await
    .expect("seed v3 task");
    sqlx::query(
        "INSERT INTO build_attempts (
            attempt_id, task_id, environment_id, attempt_number, status,
            created_at, updated_at
         ) VALUES ($1, $2, $3, 1, 'pending', now(), now())",
    )
    .bind(&legacy_attempt_id)
    .bind(&legacy_task_id)
    .bind(&env_v3)
    .execute(&pool)
    .await
    .expect("seed v3 attempt");

    let get_v3 = get_task(address, &legacy_task_id, &read_v3, &unique("req")).await;
    assert!(get_v3.starts_with("HTTP/1.1 200 OK"), "{get_v3}");
    let get_v3_dto: TaskGetResponse =
        serde_json::from_str(response_body(&get_v3)).expect("parse v3 get dto");
    get_v3_dto
        .validate()
        .expect("upgraded v3 GET response must validate cleanly");
    assert_eq!(
        get_v3_dto.source.as_ref().and_then(|s| s.head_revision),
        None
    );

    let mut ws_v3 = connect_and_register(address, &runner_v3, &worker_v3, &env_v3).await;
    let v3_frame = recv_task_json(&mut ws_v3).await;
    let v3_msg = decode_ws_message(&v3_frame)
        .expect("worker WS decoder must accept upgraded v3 CL task frame");
    match v3_msg {
        WsMessage::Task {
            task_id,
            attempt_id,
            source,
            ..
        } => {
            assert_eq!(task_id, legacy_task_id);
            assert_eq!(attempt_id, legacy_attempt_id);
            assert_eq!(
                source.as_ref().and_then(|s| s.cl_link.as_deref()),
                Some("cl-v3-upgrade")
            );
            assert_eq!(source.as_ref().and_then(|s| s.head_revision), None);
        }
        other => panic!("expected WsMessage::Task for v3 row, got {other:?}"),
    }
    let _ = ws_v3.close(None).await;

    // 2. Concurrent stale-trigger race: launch rev = 1 and rev = 2 simultaneously behind a Barrier
    //    across multiple rounds and verify deterministic watermark & active-task invariants.
    for round in 0..8 {
        let env_race = unique(&format!("race{round}"));
        let cl_link = unique("clrace");
        let write_token = http_token(&session, &env_race, "task.write");
        let barrier = Arc::new(Barrier::new(2));

        let req_rev1 = TaskCreateRequest {
            operation: Default::default(),
            namespace: "orion.v1".to_owned(),
            version: 1,
            environment_id: env_race.clone(),
            targets: vec!["//app:server".to_owned()],
            source: Some(TaskSourceRef {
                repo_path: "/project/orion2".to_owned(),
                commit_sha: sha_a.to_owned(),
                cl_link: Some(cl_link.clone()),
                ref_name: Some(format!("refs/cl/{cl_link}")),
                head_revision: Some(1),
            }),
        };
        let req_rev2 = TaskCreateRequest {
            operation: Default::default(),
            namespace: "orion.v1".to_owned(),
            version: 1,
            environment_id: env_race.clone(),
            targets: vec!["//app:server".to_owned()],
            source: Some(TaskSourceRef {
                repo_path: "/project/orion2".to_owned(),
                commit_sha: sha_b.to_owned(),
                cl_link: Some(cl_link.clone()),
                ref_name: Some(format!("refs/cl/{cl_link}")),
                head_revision: Some(2),
            }),
        };

        let body1 = serde_json::to_string(&req_rev1).expect("rev1 json");
        let body2 = serde_json::to_string(&req_rev2).expect("rev2 json");
        let tok1 = write_token.clone();
        let tok2 = write_token.clone();
        let b1 = Arc::clone(&barrier);
        let b2 = Arc::clone(&barrier);

        let h1 = tokio::spawn(async move {
            b1.wait().await;
            post_task(address, &tok1, &unique("req"), &unique("idem"), &body1).await
        });
        let h2 = tokio::spawn(async move {
            b2.wait().await;
            post_task(address, &tok2, &unique("req"), &unique("idem"), &body2).await
        });

        let (resp1, resp2) = tokio::join!(h1, h2);
        let resp1 = resp1.expect("join rev1");
        let resp2 = resp2.expect("join rev2");

        // Higher revision (rev 2) MUST always succeed.
        assert!(resp2.starts_with("HTTP/1.1 200 OK"), "rev2 failed: {resp2}");
        let rev2_dto: TaskCreateResponse =
            serde_json::from_str(response_body(&resp2)).expect("rev2 dto");

        // Final watermark MUST always be (2, sha_b).
        let wm: (i64, String) = sqlx::query_as(
            "SELECT accepted_head_revision, head_commit_sha
             FROM cl_head_watermarks
             WHERE environment_id = $1 AND cl_link = $2",
        )
        .bind(&env_race)
        .bind(&cl_link)
        .fetch_one(&pool)
        .await
        .expect("race watermark");
        assert_eq!(wm, (2, sha_b.to_owned()));

        // rev 2 task MUST remain active (never cancelled by stale rev 1).
        let rev2_status: String = sqlx::query_scalar(
            "SELECT status FROM tasks WHERE environment_id = $1 AND task_id = $2",
        )
        .bind(&env_race)
        .bind(&rev2_dto.task_id)
        .fetch_one(&pool)
        .await
        .expect("rev2 status");
        assert_eq!(rev2_status, "accepted");

        if resp1.starts_with("HTTP/1.1 200 OK") {
            // rev 1 committed first, then rev 2 atomically superseded & cancelled it.
            let rev1_dto: TaskCreateResponse =
                serde_json::from_str(response_body(&resp1)).expect("rev1 dto");
            let rev1_status: String = sqlx::query_scalar(
                "SELECT status FROM tasks WHERE environment_id = $1 AND task_id = $2",
            )
            .bind(&env_race)
            .bind(&rev1_dto.task_id)
            .fetch_one(&pool)
            .await
            .expect("rev1 status");
            assert_eq!(rev1_status, "cancelled");
            let total_tasks: i64 =
                sqlx::query_scalar("SELECT count(*) FROM tasks WHERE environment_id = $1")
                    .bind(&env_race)
                    .fetch_one(&pool)
                    .await
                    .expect("race task count");
            assert_eq!(total_tasks, 2);
        } else {
            // rev 2 committed first, so rev 1 MUST fail closed with 409 stale_head_revision and zero row.
            assert!(
                resp1.starts_with("HTTP/1.1 409 Conflict"),
                "expected 409 stale_head_revision for rev1, got: {resp1}"
            );
            let err1: ErrorEnvelope =
                serde_json::from_str(response_body(&resp1)).expect("rev1 err");
            assert_eq!(err1.code(), ErrorEnvelope::STALE_HEAD_REVISION);
            let total_tasks: i64 =
                sqlx::query_scalar("SELECT count(*) FROM tasks WHERE environment_id = $1")
                    .bind(&env_race)
                    .fetch_one(&pool)
                    .await
                    .expect("race task count");
            assert_eq!(total_tasks, 1);
        }
    }

    server.abort();
}
