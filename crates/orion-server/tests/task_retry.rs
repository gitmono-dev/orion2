use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use orion_contracts::{
    ErrorEnvelope, JwtClaims, RetryRequest, RetryResponse, SERVER_HTTP_JWT_POLICY,
    SERVER_RUNNER_JWT_POLICY, TaskCreateRequest, TaskCreateResponse, TaskSourceRef,
    WorkerSessionListResponse, WsMessage,
};
use orion_db::{OrionDb, RandomIdGenerator, SubmitTask, SystemClock};
use orion_server::AppState;
use orion_test_support::{InfraSession, encode_test_jwt};
use tokio::sync::Barrier;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

static UNIQUE_SEQ: AtomicU64 = AtomicU64::new(0);

fn unique(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    let seq = UNIQUE_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{nanos}-{seq}")
}

fn valid_claims(suffix: &str, environment_id: &str, scope: &str) -> JwtClaims {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_secs() as i64;
    JwtClaims {
        iss: SERVER_HTTP_JWT_POLICY.iss.to_owned(),
        aud: vec![SERVER_HTTP_JWT_POLICY.aud.to_owned()],
        sub: "service01".to_owned(),
        environment_id: environment_id.to_owned(),
        scope: scope.to_owned(),
        exp: now + 60,
        nbf: now,
        jti: format!("jti-{suffix}"),
    }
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
        jti: unique("jti-runner"),
    };
    encode_test_jwt(secret, &claims).expect("runner jwt")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TaskTableCounts {
    attempts: i64,
    outbox: i64,
    lifecycle: i64,
    audit: i64,
}

async fn task_table_counts(pool: &sqlx::PgPool, env_id: &str, task_id: &str) -> TaskTableCounts {
    let attempts: i64 =
        sqlx::query_scalar("SELECT count(*) FROM build_attempts WHERE task_id = $1")
            .bind(task_id)
            .fetch_one(pool)
            .await
            .expect("attempt count");
    let outbox: i64 =
        sqlx::query_scalar("SELECT count(*) FROM ci_callback_outbox WHERE task_id = $1")
            .bind(task_id)
            .fetch_one(pool)
            .await
            .expect("outbox count");
    let lifecycle: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM lifecycle_events WHERE environment_id = $1 AND task_id = $2",
    )
    .bind(env_id)
    .bind(task_id)
    .fetch_one(pool)
    .await
    .expect("lifecycle count");
    let audit: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE environment_id = $1 AND resource_id = $2",
    )
    .bind(env_id)
    .bind(task_id)
    .fetch_one(pool)
    .await
    .expect("audit count");
    TaskTableCounts {
        attempts,
        outbox,
        lifecycle,
        audit,
    }
}

async fn spawn_app(state: AppState) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let address = listener.local_addr().expect("local address");
    let server = tokio::spawn(async move {
        axum::serve(listener, orion_server::router(state))
            .await
            .expect("serve app");
    });
    (address, server)
}

async fn http_request(
    address: SocketAddr,
    method: &str,
    path: &str,
    headers: &str,
    body: &str,
) -> (u16, String) {
    let method = method.to_owned();
    let path = path.to_owned();
    let headers = headers.to_owned();
    let body = body.to_owned();
    let raw = tokio::time::timeout(
        Duration::from_secs(10),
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
    .expect("request timeout")
    .expect("join client");
    let (head, resp_body) = raw.split_once("\r\n\r\n").expect("HTTP response split");
    let status = head
        .lines()
        .next()
        .expect("status line")
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse::<u16>()
        .expect("numeric status");
    (status, resp_body.to_owned())
}

async fn post_create(
    address: SocketAddr,
    token: &str,
    request_id: &str,
    idempotency_key: &str,
    payload: &TaskCreateRequest,
) -> (u16, String) {
    let body = serde_json::to_string(payload).expect("serialize create request");
    let headers = format!(
        "content-type: application/json\r\ncontent-length: {}\r\nauthorization: Bearer {}\r\nx-request-id: {}\r\nidempotency-key: {}\r\n",
        body.len(),
        token,
        request_id,
        idempotency_key
    );
    http_request(address, "POST", "/v1/tasks", &headers, &body).await
}

async fn post_retry(
    address: SocketAddr,
    task_id: &str,
    token: &str,
    request_id: &str,
    idempotency_keys: &[&str],
) -> (u16, String) {
    let body = serde_json::to_string(&RetryRequest::example()).expect("serialize retry request");
    let mut headers = format!(
        "content-type: application/json\r\ncontent-length: {}\r\nauthorization: Bearer {}\r\nx-request-id: {}\r\n",
        body.len(),
        token,
        request_id
    );
    for key in idempotency_keys {
        headers.push_str(&format!("idempotency-key: {key}\r\n"));
    }
    let path = format!("/v1/tasks/{task_id}/retry");
    http_request(address, "POST", &path, &headers, &body).await
}

async fn wait_for_live_worker_registered(address: SocketAddr, read_token: &str, worker_id: &str) {
    let mut observed_live = false;
    for _ in 0..80 {
        let headers = format!(
            "authorization: Bearer {read_token}\r\nx-request-id: {}\r\n",
            unique("req-wstatus")
        );
        let (status, body) = http_request(address, "GET", "/v1/workers/status", &headers, "").await;
        assert_eq!(status, 200, "GET /v1/workers/status failed: {body}");
        let parsed: WorkerSessionListResponse =
            serde_json::from_str(&body).expect("worker status json");
        if parsed
            .items
            .iter()
            .any(|item| item.worker_id == worker_id && item.status == "connected" && item.connected)
        {
            observed_live = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        observed_live,
        "worker {worker_id} did not become live in WorkerRegistry before deadline"
    );
}

/// Waits until the server has finished the dispatch it makes when a worker connects.
///
/// `run_connection` answers a Ping only after that dispatch. A dispatch made by the test before
/// then can overlap it, and both send the same active lease.
async fn sync_worker_connection(
    worker: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) {
    worker
        .send(Message::Ping(b"clb05-sync".to_vec().into()))
        .await
        .expect("send sync ping");
    let sync_pong = tokio::time::timeout(Duration::from_secs(5), worker.next())
        .await
        .expect("sync pong timeout")
        .expect("ws stream open")
        .expect("sync pong frame");
    assert_eq!(sync_pong, Message::Pong(b"clb05-sync".to_vec().into()));
}

async fn fail_task_and_latest_attempt(pool: &sqlx::PgPool, task_id: &str, attempt_id: &str) {
    sqlx::query("UPDATE build_attempts SET status = 'failed' WHERE attempt_id = $1")
        .bind(attempt_id)
        .execute(pool)
        .await
        .expect("fail attempt");
    sqlx::query("UPDATE tasks SET status = 'failed' WHERE task_id = $1")
        .bind(task_id)
        .execute(pool)
        .await
        .expect("fail task");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn clb05_non_cl_retry_compat_and_invalid_idempotency_key_rejection() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pg pool");
    orion_db::migrate(&pool).await.expect("migrate");
    let state = AppState::connect(&url, session.jwt_hmac_secret())
        .await
        .expect("app state");
    let (address, server) = spawn_app(state).await;

    let env_id = unique("env-clb05-noncl");
    let token = encode_test_jwt(
        session.jwt_hmac_secret(),
        &valid_claims(&unique("write"), &env_id, "task.write"),
    )
    .expect("jwt");

    let (status, body) = post_create(
        address,
        &token,
        &unique("req"),
        &unique("idem"),
        &TaskCreateRequest {
            operation: Default::default(),
            namespace: "orion.v1".to_owned(),
            version: 1,
            environment_id: env_id.clone(),
            targets: vec!["//app:server".to_owned()],
            source: None,
        },
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let created: TaskCreateResponse = serde_json::from_str(&body).expect("create response");
    fail_task_and_latest_attempt(&pool, &created.task_id, &created.attempt_id).await;

    let counts_before_bad = task_table_counts(&pool, &env_id, &created.task_id).await;

    // Invalid or duplicate Idempotency-Key must be rejected with 400 invalid_request and 0 new rows.
    for bad_keys in [
        vec![""],
        vec!["../escape"],
        vec!["bad space"],
        vec!["retry-key-a", "retry-key-b"],
    ] {
        let (bad_status, bad_body) =
            post_retry(address, &created.task_id, &token, &unique("req"), &bad_keys).await;
        assert_eq!(bad_status, 400, "keys={bad_keys:?} body={bad_body}");
        let err: ErrorEnvelope = serde_json::from_str(&bad_body).expect("error json");
        assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
    }
    let counts_after_bad = task_table_counts(&pool, &env_id, &created.task_id).await;
    assert_eq!(counts_after_bad, counts_before_bad);

    // Omitting Idempotency-Key on non-CL task preserves 100% backward compatibility.
    let (retry_status, retry_body) =
        post_retry(address, &created.task_id, &token, &unique("req"), &[]).await;
    assert_eq!(retry_status, 200, "{retry_body}");
    let retried: RetryResponse = serde_json::from_str(&retry_body).expect("retry response");
    assert_eq!(retried.task_id, created.task_id);
    assert_ne!(retried.attempt_id, created.attempt_id);

    let counts_after_retry = task_table_counts(&pool, &env_id, &created.task_id).await;
    assert_eq!(counts_after_retry.attempts, counts_before_bad.attempts + 1);
    assert_eq!(counts_after_retry.outbox, 0);
    assert_eq!(
        counts_after_retry.lifecycle,
        counts_before_bad.lifecycle + 1
    );
    assert_eq!(counts_after_retry.audit, counts_before_bad.audit + 1);

    server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn clb05_retry_idempotency_key_replays_attempt_without_extra_rows() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pg pool");
    orion_db::migrate(&pool).await.expect("migrate");
    let state = AppState::connect(&url, session.jwt_hmac_secret())
        .await
        .expect("app state");
    let (address, server) = spawn_app(state).await;

    let env_id = unique("env-clb05-idem");
    let cl_link = unique("cl-idem");
    let token = encode_test_jwt(
        session.jwt_hmac_secret(),
        &valid_claims(&unique("write"), &env_id, "task.write"),
    )
    .expect("jwt");

    let (status, body) = post_create(
        address,
        &token,
        &unique("req"),
        &unique("idem"),
        &TaskCreateRequest {
            operation: Default::default(),
            namespace: "orion.v1".to_owned(),
            version: 1,
            environment_id: env_id.clone(),
            targets: vec!["//app:server".to_owned()],
            source: Some(TaskSourceRef {
                repo_path: "/project/orion2".to_owned(),
                commit_sha: SHA_A.to_owned(),
                cl_link: Some(cl_link.clone()),
                ref_name: Some(format!("refs/cl/{cl_link}")),
                head_revision: Some(1),
            }),
        },
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let created: TaskCreateResponse = serde_json::from_str(&body).expect("create response");
    fail_task_and_latest_attempt(&pool, &created.task_id, &created.attempt_id).await;

    let retry_key = unique("retry-key");
    let (first_status, first_body) = post_retry(
        address,
        &created.task_id,
        &token,
        &unique("req"),
        &[retry_key.as_str()],
    )
    .await;
    assert_eq!(first_status, 200, "{first_body}");
    let first_retry: RetryResponse = serde_json::from_str(&first_body).expect("first retry");
    assert_eq!(first_retry.task_id, created.task_id);
    assert_ne!(first_retry.attempt_id, created.attempt_id);

    let counts_after_first = task_table_counts(&pool, &env_id, &created.task_id).await;
    assert_eq!(counts_after_first.attempts, 2);
    assert_eq!(counts_after_first.outbox, 2);
    assert_eq!(counts_after_first.lifecycle, 2);
    assert_eq!(counts_after_first.audit, 2);

    // Replay with the same Idempotency-Key while task is accepted returns the same attempt_id and adds 0 rows.
    let (replay_status, replay_body) = post_retry(
        address,
        &created.task_id,
        &token,
        &unique("req"),
        &[retry_key.as_str()],
    )
    .await;
    assert_eq!(replay_status, 200, "{replay_body}");
    let replayed: RetryResponse = serde_json::from_str(&replay_body).expect("replay retry");
    assert_eq!(replayed.task_id, created.task_id);
    assert_eq!(replayed.attempt_id, first_retry.attempt_id);
    assert_eq!(
        task_table_counts(&pool, &env_id, &created.task_id).await,
        counts_after_first
    );

    // Even after the retried attempt fails again, replaying the SAME key returns att-2 with 0 new rows.
    fail_task_and_latest_attempt(&pool, &created.task_id, &first_retry.attempt_id).await;
    let (replay2_status, replay2_body) = post_retry(
        address,
        &created.task_id,
        &token,
        &unique("req"),
        &[retry_key.as_str()],
    )
    .await;
    assert_eq!(replay2_status, 200, "{replay2_body}");
    let replayed2: RetryResponse = serde_json::from_str(&replay2_body).expect("replay2 retry");
    assert_eq!(replayed2.attempt_id, first_retry.attempt_id);
    assert_eq!(
        task_table_counts(&pool, &env_id, &created.task_id).await,
        counts_after_first
    );

    // Concurrent identical retries with a fresh Idempotency-Key serialize cleanly to the exact same attempt_id
    // and insert exactly +1 row across build_attempts, ci_callback_outbox, lifecycle_events, and audit_events.
    let concurrent_key = unique("retry-conc");
    let barrier = Arc::new(Barrier::new(2));
    let (r1, r2) = tokio::join!(
        {
            let barrier = Arc::clone(&barrier);
            let task_id = created.task_id.clone();
            let token = token.clone();
            let key = concurrent_key.clone();
            async move {
                barrier.wait().await;
                post_retry(address, &task_id, &token, &unique("req"), &[key.as_str()]).await
            }
        },
        {
            let barrier = Arc::clone(&barrier);
            let task_id = created.task_id.clone();
            let token = token.clone();
            let key = concurrent_key.clone();
            async move {
                barrier.wait().await;
                post_retry(address, &task_id, &token, &unique("req"), &[key.as_str()]).await
            }
        }
    );
    assert_eq!(r1.0, 200, "r1={}", r1.1);
    assert_eq!(r2.0, 200, "r2={}", r2.1);
    let parsed1: RetryResponse = serde_json::from_str(&r1.1).expect("r1 json");
    let parsed2: RetryResponse = serde_json::from_str(&r2.1).expect("r2 json");
    assert_eq!(parsed1.attempt_id, parsed2.attempt_id);
    assert_ne!(parsed1.attempt_id, first_retry.attempt_id);

    let counts_final = task_table_counts(&pool, &env_id, &created.task_id).await;
    assert_eq!(counts_final.attempts, counts_after_first.attempts + 1);
    assert_eq!(counts_final.outbox, counts_after_first.outbox + 1);
    assert_eq!(counts_final.lifecycle, counts_after_first.lifecycle + 1);
    assert_eq!(counts_final.audit, counts_after_first.audit + 1);

    server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn clb05_replay_does_not_dispatch_or_insert_lifecycle_with_connected_worker() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pg pool");
    orion_db::migrate(&pool).await.expect("migrate");
    let state = AppState::connect(&url, session.jwt_hmac_secret())
        .await
        .expect("app state");
    let (address, server) = spawn_app(state).await;

    let env_id = unique("env-clb05-ws");
    let worker_id = unique("worker-clb05");
    let http_token = encode_test_jwt(
        session.jwt_hmac_secret(),
        &valid_claims(&unique("write"), &env_id, "task.write"),
    )
    .expect("http jwt");
    let read_token = encode_test_jwt(
        session.jwt_hmac_secret(),
        &valid_claims(&unique("read"), &env_id, "task.read"),
    )
    .expect("read jwt");

    // 1. Seed a failed non-CL task before worker connects so the worker stays idle on connect.
    let db = OrionDb::new(pool.clone(), SystemClock, RandomIdGenerator);
    let task_a = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: env_id.clone(),
            idempotency_key: unique("idem-a"),
            targets: vec!["//app:server".to_owned()],
            source: None,
            request_id: unique("req-a"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("seed task_a");
    fail_task_and_latest_attempt(&pool, &task_a.task_id, &task_a.attempt_id).await;

    // 2. Connect a live WS worker and register it.
    let runner_jwt = runner_token(session.jwt_hmac_secret(), &env_id, &worker_id);
    let mut ws_req = format!("ws://{address}/v1/workers")
        .into_client_request()
        .expect("ws req");
    ws_req.headers_mut().insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {runner_jwt}")).expect("auth header"),
    );
    ws_req.headers_mut().insert(
        "x-request-id",
        HeaderValue::from_str(&unique("req-ws")).expect("req header"),
    );
    let (mut ws_stream, _) = tokio_tungstenite::connect_async(ws_req)
        .await
        .expect("ws connect");
    let register = WsMessage::Register {
        namespace: "orion.v1".to_owned(),
        version: 1,
        worker_id: worker_id.clone(),
        environment_id: env_id.clone(),
        hostname: "host-clb05".to_owned(),
    };
    ws_stream
        .send(Message::Text(
            serde_json::to_string(&register)
                .expect("encode register")
                .into(),
        ))
        .await
        .expect("send register");

    // Wait until the worker is live in both DB and in-memory WorkerRegistry (fail if deadline expires).
    wait_for_live_worker_registered(address, &read_token, &worker_id).await;
    sync_worker_connection(&mut ws_stream).await;

    // 3. First retry with Idempotency-Key creates att-2 and dispatches it to the connected worker.
    let retry_key = unique("ws-retry-key");
    let (s1, b1) = post_retry(
        address,
        &task_a.task_id,
        &http_token,
        &unique("req"),
        &[retry_key.as_str()],
    )
    .await;
    assert_eq!(s1, 200, "{b1}");
    let retried: RetryResponse = serde_json::from_str(&b1).expect("retry response");
    let frame = tokio::time::timeout(Duration::from_secs(5), ws_stream.next())
        .await
        .expect("worker should receive initial retry dispatch")
        .expect("ws stream open")
        .expect("ws text frame");
    let dispatched: WsMessage = match frame {
        Message::Text(text) => serde_json::from_str(&text).expect("decode WsMessage::Task"),
        other => panic!("unexpected ws frame: {other:?}"),
    };
    match dispatched {
        WsMessage::Task {
            task_id,
            attempt_id,
            ..
        } => {
            assert_eq!(task_id, task_a.task_id);
            assert_eq!(attempt_id, retried.attempt_id);
        }
        other => panic!("expected WsMessage::Task, got {other:?}"),
    }

    // 4. Connect a SECOND idle WS worker (0 active leases) BEFORE inserting an un-dispatched
    //    pending task_b directly in DB. Because worker_idle is idle with 0 active leases, ANY
    //    call to `try_dispatch_environment` during replay would immediately lease task_b to
    //    worker_idle (inserting an `attempt.leased` lifecycle row and sending WsMessage::Task)
    //    AND resend task_a's active lease to worker_1.
    let idle_worker_id = unique("worker-clb05-idle");
    let idle_jwt = runner_token(session.jwt_hmac_secret(), &env_id, &idle_worker_id);
    let mut idle_ws_req = format!("ws://{address}/v1/workers")
        .into_client_request()
        .expect("idle ws req");
    idle_ws_req.headers_mut().insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {idle_jwt}")).expect("idle auth header"),
    );
    idle_ws_req.headers_mut().insert(
        "x-request-id",
        HeaderValue::from_str(&unique("req-ws-idle")).expect("idle req header"),
    );
    let (mut idle_ws_stream, _) = tokio_tungstenite::connect_async(idle_ws_req)
        .await
        .expect("idle ws connect");
    let idle_register = WsMessage::Register {
        namespace: "orion.v1".to_owned(),
        version: 1,
        worker_id: idle_worker_id.clone(),
        environment_id: env_id.clone(),
        hostname: "host-clb05-idle".to_owned(),
    };
    idle_ws_stream
        .send(Message::Text(
            serde_json::to_string(&idle_register)
                .expect("encode idle register")
                .into(),
        ))
        .await
        .expect("send idle register");
    // Wait until worker_idle is live in both DB and in-memory WorkerRegistry (fail if deadline expires).
    wait_for_live_worker_registered(address, &read_token, &idle_worker_id).await;
    sync_worker_connection(&mut idle_ws_stream).await;
    let idle_active_leases: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM dispatch_leases
         WHERE environment_id = $1 AND worker_id = $2 AND status IN ('claimed', 'acked')",
    )
    .bind(&env_id)
    .bind(&idle_worker_id)
    .fetch_one(&pool)
    .await
    .expect("idle active leases");
    assert_eq!(idle_active_leases, 0);

    let task_b = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: env_id.clone(),
            idempotency_key: unique("idem-b"),
            targets: vec!["//app:other".to_owned()],
            source: None,
            request_id: unique("req-b"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("seed task_b");

    let task_a_before = task_table_counts(&pool, &env_id, &task_a.task_id).await;
    let env_lifecycle_before: i64 =
        sqlx::query_scalar("SELECT count(*) FROM lifecycle_events WHERE environment_id = $1")
            .bind(&env_id)
            .fetch_one(&pool)
            .await
            .expect("env lifecycle before");
    let env_audit_before: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE environment_id = $1")
            .bind(&env_id)
            .fetch_one(&pool)
            .await
            .expect("env audit before");

    // 5. Replay the exact same Idempotency-Key.
    let (s2, b2) = post_retry(
        address,
        &task_a.task_id,
        &http_token,
        &unique("req"),
        &[retry_key.as_str()],
    )
    .await;
    assert_eq!(s2, 200, "{b2}");
    let replayed: RetryResponse = serde_json::from_str(&b2).expect("replayed response");
    assert_eq!(replayed.attempt_id, retried.attempt_id);

    // Must NOT resend active lease to worker_1 OR dispatch task_b to idle_worker.
    assert!(
        tokio::time::timeout(Duration::from_millis(250), ws_stream.next())
            .await
            .is_err(),
        "replay must not resend active lease to worker_1"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(250), idle_ws_stream.next())
            .await
            .is_err(),
        "replay must not dispatch pending task_b to idle worker"
    );

    // Zero extra rows in any table (per-task and environment-wide), and task_b stays pending.
    assert_eq!(
        task_table_counts(&pool, &env_id, &task_a.task_id).await,
        task_a_before
    );
    let env_lifecycle_after: i64 =
        sqlx::query_scalar("SELECT count(*) FROM lifecycle_events WHERE environment_id = $1")
            .bind(&env_id)
            .fetch_one(&pool)
            .await
            .expect("env lifecycle after");
    let env_audit_after: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE environment_id = $1")
            .bind(&env_id)
            .fetch_one(&pool)
            .await
            .expect("env audit after");
    assert_eq!(env_lifecycle_after, env_lifecycle_before);
    assert_eq!(env_audit_after, env_audit_before);
    let task_b_attempt_status: String =
        sqlx::query_scalar("SELECT status FROM build_attempts WHERE attempt_id = $1")
            .bind(&task_b.attempt_id)
            .fetch_one(&pool)
            .await
            .expect("task_b attempt status");
    assert_eq!(task_b_attempt_status, "pending");

    server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn clb05_retry_stale_cancelled_and_failed_cl_tasks_rejected_with_409_stale_head_revision() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pg pool");
    orion_db::migrate(&pool).await.expect("migrate");
    let state = AppState::connect(&url, session.jwt_hmac_secret())
        .await
        .expect("app state");
    let (address, server) = spawn_app(state).await;

    let env_id = unique("env-clb05-stale");
    let cl_link = unique("cl-stale");
    let token = encode_test_jwt(
        session.jwt_hmac_secret(),
        &valid_claims(&unique("write"), &env_id, "task.write"),
    )
    .expect("jwt");

    // 1. Submit rev 1 (stays accepted) and a second rev 1 task that fails before rev 2 arrives.
    let (s1, b1) = post_create(
        address,
        &token,
        &unique("req"),
        &unique("idem"),
        &TaskCreateRequest {
            operation: Default::default(),
            namespace: "orion.v1".to_owned(),
            version: 1,
            environment_id: env_id.clone(),
            targets: vec!["//app:server".to_owned()],
            source: Some(TaskSourceRef {
                repo_path: "/project/orion2".to_owned(),
                commit_sha: SHA_A.to_owned(),
                cl_link: Some(cl_link.clone()),
                ref_name: Some(format!("refs/cl/{cl_link}")),
                head_revision: Some(1),
            }),
        },
    )
    .await;
    assert_eq!(s1, 200, "{b1}");
    let rev1_cancelled: TaskCreateResponse = serde_json::from_str(&b1).expect("rev1 cancelled");

    let (s1b, b1b) = post_create(
        address,
        &token,
        &unique("req"),
        &unique("idem"),
        &TaskCreateRequest {
            operation: Default::default(),
            namespace: "orion.v1".to_owned(),
            version: 1,
            environment_id: env_id.clone(),
            targets: vec!["//app:server".to_owned()],
            source: Some(TaskSourceRef {
                repo_path: "/project/orion2".to_owned(),
                commit_sha: SHA_A.to_owned(),
                cl_link: Some(cl_link.clone()),
                ref_name: Some(format!("refs/cl/{cl_link}")),
                head_revision: Some(1),
            }),
        },
    )
    .await;
    assert_eq!(s1b, 200, "{b1b}");
    let rev1_failed: TaskCreateResponse = serde_json::from_str(&b1b).expect("rev1 failed");
    fail_task_and_latest_attempt(&pool, &rev1_failed.task_id, &rev1_failed.attempt_id).await;

    // Seed an existing keyed retry while rev 1 is still current so we can verify watermark
    // precedence when that exact existing key is replayed after the CL head advances to rev 2.
    let existing_rev1_retry_key = unique("existing-rev1-retry");
    let (s_seed_retry, b_seed_retry) = post_retry(
        address,
        &rev1_failed.task_id,
        &token,
        &unique("req"),
        &[existing_rev1_retry_key.as_str()],
    )
    .await;
    assert_eq!(s_seed_retry, 200, "{b_seed_retry}");
    let rev1_retried: RetryResponse = serde_json::from_str(&b_seed_retry).expect("seed retry");
    fail_task_and_latest_attempt(&pool, &rev1_failed.task_id, &rev1_retried.attempt_id).await;

    // 2. Advance CL to rev 2 (cancels rev1_cancelled; leaves rev1_failed terminal).
    let (s2, b2) = post_create(
        address,
        &token,
        &unique("req"),
        &unique("idem"),
        &TaskCreateRequest {
            operation: Default::default(),
            namespace: "orion.v1".to_owned(),
            version: 1,
            environment_id: env_id.clone(),
            targets: vec!["//app:server".to_owned()],
            source: Some(TaskSourceRef {
                repo_path: "/project/orion2".to_owned(),
                commit_sha: SHA_B.to_owned(),
                cl_link: Some(cl_link.clone()),
                ref_name: Some(format!("refs/cl/{cl_link}")),
                head_revision: Some(2),
            }),
        },
    )
    .await;
    assert_eq!(s2, 200, "{b2}");

    let cancelled_status: String =
        sqlx::query_scalar("SELECT status FROM tasks WHERE task_id = $1")
            .bind(&rev1_cancelled.task_id)
            .fetch_one(&pool)
            .await
            .expect("rev1 status");
    assert_eq!(cancelled_status, "cancelled");

    for target_task_id in [&rev1_cancelled.task_id, &rev1_failed.task_id] {
        let counts_before = task_table_counts(&pool, &env_id, target_task_id).await;

        let retry_key = unique("stale-retry");
        let mut key_cases = vec![Vec::<&str>::new(), vec![retry_key.as_str()]];
        if target_task_id == &rev1_failed.task_id {
            // Replaying an existing key bound to rev 1 after watermark advanced to rev 2 must
            // fail closed with 409 stale_head_revision (watermark check precedes key replay).
            key_cases.push(vec![existing_rev1_retry_key.as_str()]);
        }
        for keys in key_cases {
            let (st, resp_body) =
                post_retry(address, target_task_id, &token, &unique("req"), &keys).await;
            assert_eq!(st, 409, "task={target_task_id} body={resp_body}");
            let err: ErrorEnvelope = serde_json::from_str(&resp_body).expect("error envelope");
            assert_eq!(err.code(), ErrorEnvelope::STALE_HEAD_REVISION);
        }

        let counts_after = task_table_counts(&pool, &env_id, target_task_id).await;
        assert_eq!(counts_after, counts_before);
    }

    server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn clb05_concurrent_retry_vs_head_advance_race() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pg pool");
    orion_db::migrate(&pool).await.expect("migrate");
    let state = AppState::connect(&url, session.jwt_hmac_secret())
        .await
        .expect("app state");
    let (address, server) = spawn_app(state).await;

    for round in 0..8 {
        let env_id = unique(&format!("env-clb05-race-{round}"));
        let cl_link = unique(&format!("cl-race-{round}"));
        let token = encode_test_jwt(
            session.jwt_hmac_secret(),
            &valid_claims(&unique("write"), &env_id, "task.write"),
        )
        .expect("jwt");

        let (s1, b1) = post_create(
            address,
            &token,
            &unique("req"),
            &unique("idem"),
            &TaskCreateRequest {
                operation: Default::default(),
                namespace: "orion.v1".to_owned(),
                version: 1,
                environment_id: env_id.clone(),
                targets: vec!["//app:server".to_owned()],
                source: Some(TaskSourceRef {
                    repo_path: "/project/orion2".to_owned(),
                    commit_sha: SHA_A.to_owned(),
                    cl_link: Some(cl_link.clone()),
                    ref_name: Some(format!("refs/cl/{cl_link}")),
                    head_revision: Some(1),
                }),
            },
        )
        .await;
        assert_eq!(s1, 200, "round {round}: {b1}");
        let rev1: TaskCreateResponse = serde_json::from_str(&b1).expect("rev1 response");
        fail_task_and_latest_attempt(&pool, &rev1.task_id, &rev1.attempt_id).await;

        let barrier = Arc::new(Barrier::new(2));
        let rev2_payload = TaskCreateRequest {
            operation: Default::default(),
            namespace: "orion.v1".to_owned(),
            version: 1,
            environment_id: env_id.clone(),
            targets: vec!["//app:server".to_owned()],
            source: Some(TaskSourceRef {
                repo_path: "/project/orion2".to_owned(),
                commit_sha: SHA_B.to_owned(),
                cl_link: Some(cl_link.clone()),
                ref_name: Some(format!("refs/cl/{cl_link}")),
                head_revision: Some(2),
            }),
        };

        let (retry_res, rev2_res) = tokio::join!(
            {
                let barrier = Arc::clone(&barrier);
                let task_id = rev1.task_id.clone();
                let token = token.clone();
                let retry_key = unique(&format!("race-retry-{round}"));
                async move {
                    barrier.wait().await;
                    post_retry(
                        address,
                        &task_id,
                        &token,
                        &unique("req"),
                        &[retry_key.as_str()],
                    )
                    .await
                }
            },
            {
                let barrier = Arc::clone(&barrier);
                let token = token.clone();
                async move {
                    barrier.wait().await;
                    post_create(
                        address,
                        &token,
                        &unique("req"),
                        &unique("idem"),
                        &rev2_payload,
                    )
                    .await
                }
            }
        );

        // Head advance to rev 2 must always succeed.
        assert_eq!(rev2_res.0, 200, "round {round} rev2: {}", rev2_res.1);
        let rev2: TaskCreateResponse = serde_json::from_str(&rev2_res.1).expect("rev2 json");

        // Watermark must be strictly at (2, SHA_B).
        let wm: (i64, String) = sqlx::query_as(
            "SELECT accepted_head_revision, head_commit_sha
             FROM cl_head_watermarks
             WHERE environment_id = $1 AND cl_link = $2",
        )
        .bind(&env_id)
        .bind(&cl_link)
        .fetch_one(&pool)
        .await
        .expect("watermark");
        assert_eq!(wm, (2, SHA_B.to_owned()), "round {round}");

        // Rev 1 must have zero active attempts regardless of linearization order.
        let active_rev1_attempts: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM build_attempts
             WHERE task_id = $1 AND status IN ('pending', 'leased', 'running')",
        )
        .bind(&rev1.task_id)
        .fetch_one(&pool)
        .await
        .expect("active rev1 attempts");
        assert_eq!(active_rev1_attempts, 0, "round {round}");

        // Rev 2 must remain active.
        let rev2_status: String = sqlx::query_scalar("SELECT status FROM tasks WHERE task_id = $1")
            .bind(&rev2.task_id)
            .fetch_one(&pool)
            .await
            .expect("rev2 status");
        assert_eq!(rev2_status, "accepted", "round {round}");

        match retry_res.0 {
            409 => {
                // Rev 2 won first -> retry was rejected with stale_head_revision and 0 new attempts.
                let err: ErrorEnvelope = serde_json::from_str(&retry_res.1).expect("409 envelope");
                assert_eq!(
                    err.code(),
                    ErrorEnvelope::STALE_HEAD_REVISION,
                    "round {round}"
                );
                let rev1_attempts: i64 =
                    sqlx::query_scalar("SELECT count(*) FROM build_attempts WHERE task_id = $1")
                        .bind(&rev1.task_id)
                        .fetch_one(&pool)
                        .await
                        .expect("rev1 attempt count");
                assert_eq!(rev1_attempts, 1, "round {round}");
            }
            200 => {
                // Retry won first -> rev 2 immediately superseded & cancelled the retried attempt.
                let retried: RetryResponse = serde_json::from_str(&retry_res.1).expect("200 retry");
                let retried_status: String =
                    sqlx::query_scalar("SELECT status FROM build_attempts WHERE attempt_id = $1")
                        .bind(&retried.attempt_id)
                        .fetch_one(&pool)
                        .await
                        .expect("retried attempt status");
                assert_eq!(retried_status, "cancelled", "round {round}");
                let cancel_outbox: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM ci_callback_outbox
                     WHERE attempt_id = $1 AND status = 'cancelled'",
                )
                .bind(&retried.attempt_id)
                .fetch_one(&pool)
                .await
                .expect("cancel outbox count");
                assert_eq!(cancel_outbox, 1, "round {round}");
            }
            other => panic!(
                "round {round}: unexpected retry status {other}: {}",
                retry_res.1
            ),
        }
    }

    server.abort();
}
