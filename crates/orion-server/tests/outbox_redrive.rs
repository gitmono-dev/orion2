use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::put;
use orion_contracts::{ErrorEnvelope, JwtClaims, SERVER_HTTP_JWT_POLICY, TaskSourceRef};
use orion_db::{OrionDb, RandomIdGenerator, SubmitClTask, SystemClock};
use orion_server::ci_callback::{
    CiCallbackDispatcher, CiCallbackPayload, MEGA2_OUTBOX_REDRIVE_PATH, RedriveOutboxResponse,
    generate_lease_owner,
};
use orion_server::mega2_webhook::{sha256_hex, verify_canonical_v2_signature};
use orion_server::{AppState, Mega2CallbackConfig, load_config};
use orion_test_support::{InfraSession, encode_test_jwt};
use tokio::sync::Mutex;

const CALLBACK_SECRET: &str = "orion2-clb08-test-mega2-callback-secret-32b";
const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

static TEST_LOCK: Mutex<()> = Mutex::const_new(());
static UNIQUE_SEQ: AtomicU64 = AtomicU64::new(0);

fn unique(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    let seq = UNIQUE_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{nanos}-{seq}")
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_secs() as i64
}

fn http_token(secret: &str, environment_id: &str, scope: &str) -> String {
    let now = unix_now();
    encode_test_jwt(
        secret,
        &JwtClaims {
            iss: SERVER_HTTP_JWT_POLICY.iss.to_owned(),
            aud: vec![SERVER_HTTP_JWT_POLICY.aud.to_owned()],
            sub: "ops-operator".to_owned(),
            environment_id: environment_id.to_owned(),
            scope: scope.to_owned(),
            exp: now + 60,
            nbf: now,
            jti: unique("jti-clb08"),
        },
    )
    .expect("http jwt")
}

async fn clear_pending_outbox(pool: &sqlx::PgPool) {
    sqlx::query("UPDATE ci_callback_outbox SET state = 'delivered' WHERE state = 'pending'")
        .execute(pool)
        .await
        .expect("clear pending outbox rows");
}

async fn post_redrive(
    address: SocketAddr,
    token: Option<&str>,
    request_id: Option<&str>,
    body: &str,
) -> (u16, String) {
    let mut headers = format!(
        "content-type: application/json\r\ncontent-length: {}\r\n",
        body.len()
    );
    if let Some(tok) = token {
        headers.push_str(&format!("authorization: Bearer {tok}\r\n"));
    }
    if let Some(req_id) = request_id {
        headers.push_str(&format!("x-request-id: {req_id}\r\n"));
    }
    let body = body.to_owned();
    let raw = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || {
            let mut stream = TcpStream::connect(address).expect("connect app");
            let request = format!(
                "POST {MEGA2_OUTBOX_REDRIVE_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n{headers}\r\n{body}"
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
    let (head, resp_body) = raw.split_once("\r\n\r\n").expect("HTTP split");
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

#[derive(Debug, Clone)]
struct VerifiedCallback {
    cl_link: String,
    timestamp: i64,
    nonce: String,
    raw_body: Vec<u8>,
    payload: CiCallbackPayload,
}

#[derive(Clone)]
struct StrictMockMega2 {
    secret: String,
    fail_with_503: Arc<std::sync::atomic::AtomicBool>,
    recorded: Arc<Mutex<Vec<VerifiedCallback>>>,
}

async fn strict_mock_handler(
    State(state): State<StrictMockMega2>,
    Path(cl_link): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, String) {
    let ts_str = headers
        .get("x-orion-timestamp")
        .and_then(|v| v.to_str().ok())
        .expect("X-Orion-Timestamp");
    let nonce = headers
        .get("x-orion-nonce")
        .and_then(|v| v.to_str().ok())
        .expect("X-Orion-Nonce")
        .to_owned();
    let sig = headers
        .get("x-orion-signature-v2")
        .and_then(|v| v.to_str().ok())
        .expect("X-Orion-Signature-V2");

    // Enforce strict ±300s timestamp skew window exactly like real mega2 (ADR-CLB-02).
    let ts = ts_str.parse::<i64>().expect("numeric timestamp");
    let now = unix_now();
    if (now - ts).abs() > 300 {
        return (
            StatusCode::UNAUTHORIZED,
            r#"{"code":"invalid_signature"}"#.to_owned(),
        );
    }
    let path = format!("/api/v1/cl/{cl_link}/checks/ci");
    assert!(
        verify_canonical_v2_signature(
            &state.secret,
            "PUT",
            &path,
            ts_str,
            &nonce,
            "",
            &sha256_hex(&body),
            sig,
        ),
        "V2 signature verification failed"
    );
    let payload: CiCallbackPayload = serde_json::from_slice(&body).expect("payload json");
    state.recorded.lock().await.push(VerifiedCallback {
        cl_link,
        timestamp: ts,
        nonce,
        raw_body: body.to_vec(),
        payload,
    });

    if state.fail_with_503.load(Ordering::SeqCst) {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            r#"{"code":"unavailable"}"#.to_owned(),
        )
    } else {
        (StatusCode::OK, r#"{"applied":true}"#.to_owned())
    }
}

async fn spawn_strict_mock(state: StrictMockMega2) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock");
    let addr = listener.local_addr().expect("mock addr");
    let router = Router::new()
        .route("/api/v1/cl/{link}/checks/ci", put(strict_mock_handler))
        .with_state(state);
    let handle = tokio::spawn(async move {
        axum::serve(listener, router).await.expect("serve mock");
    });
    (addr, handle)
}

async fn seed_cl_task(
    db: &OrionDb<SystemClock, RandomIdGenerator>,
    env_id: &str,
    cl_link: &str,
) -> String {
    db.submit_cl_task_with_watermark(SubmitClTask {
        operation: Default::default(),
        environment_id: env_id.to_owned(),
        idempotency_key: unique("idem-rd"),
        targets: vec!["//app:server".to_owned()],
        source: TaskSourceRef {
            repo_path: "/project/orion2".to_owned(),
            commit_sha: SHA_A.to_owned(),
            cl_link: Some(cl_link.to_owned()),
            ref_name: Some(format!("refs/cl/{cl_link}")),
            head_revision: Some(1),
        },
        head_revision: 1,
        request_id: unique("req-rd"),
        actor: "service01".to_owned(),
    })
    .await
    .expect("seed cl task")
    .task_id
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn clb08_startup_bounds_auth_validation_env_isolation_and_expired_skip() {
    let _guard = TEST_LOCK.lock().await;
    // 1. Verify startup config fails closed when ORION_MEGA2_OUTBOX_MAX_REDRIVE_AGE_SECS > 604800 or < 3600.
    let base_env = HashMap::from([
        ("ORION_LISTEN".to_owned(), "127.0.0.1:9".to_owned()),
        (
            "ORION_DATABASE_URL".to_owned(),
            "postgres://127.0.0.1/orion2".to_owned(),
        ),
        (
            "ORION_JWT_HMAC_SECRET".to_owned(),
            "orion2-test-only-jwt-hmac-secret-32b".to_owned(),
        ),
        (
            "ORION_S3_ENDPOINT".to_owned(),
            "http://127.0.0.1:9000".to_owned(),
        ),
        ("ORION_S3_BUCKET".to_owned(), "orion2-test".to_owned()),
        ("ORION_S3_ACCESS_KEY_ID".to_owned(), "access".to_owned()),
        (
            "ORION_S3_SECRET_ACCESS_KEY".to_owned(),
            "secret-value".to_owned(),
        ),
    ]);
    for invalid_age in ["604801", "3599"] {
        let mut env = base_env.clone();
        env.insert(
            "ORION_MEGA2_OUTBOX_MAX_REDRIVE_AGE_SECS".to_owned(),
            invalid_age.to_owned(),
        );
        load_config(|k| env.get(k).cloned())
            .expect_err("out-of-bounds max redrive age must fail closed at startup");
    }

    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pg pool");
    orion_db::migrate(&pool).await.expect("migrate");
    clear_pending_outbox(&pool).await;

    let state = AppState::connect(&url, session.jwt_hmac_secret())
        .await
        .expect("app state")
        .with_outbox_max_redrive_age_secs(3600)
        .expect("valid 3600s max age");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        axum::serve(listener, orion_server::router(state))
            .await
            .expect("serve");
    });

    let env_a = unique("env-clb08-a");
    let env_b = unique("env-clb08-b");
    let write_a = http_token(session.jwt_hmac_secret(), &env_a, "task.write");
    let read_a = http_token(session.jwt_hmac_secret(), &env_a, "task.read");

    // 2. Unauthorized (missing JWT, wrong scope task.read) -> 401 invalid_jwt.
    let (s_noauth, b_noauth) = post_redrive(address, None, Some(&unique("req")), "{}").await;
    assert_eq!(s_noauth, 401, "{b_noauth}");
    assert_eq!(
        serde_json::from_str::<ErrorEnvelope>(&b_noauth)
            .expect("401 json")
            .code(),
        ErrorEnvelope::INVALID_JWT
    );
    let (s_read, b_read) = post_redrive(address, Some(&read_a), Some(&unique("req")), "{}").await;
    assert_eq!(s_read, 401, "{b_read}");
    assert_eq!(
        serde_json::from_str::<ErrorEnvelope>(&b_read)
            .expect("401 scope json")
            .code(),
        ErrorEnvelope::INVALID_JWT
    );

    // 3. Invalid limits (0, 101, unknown field, invalid JSON) -> 400 invalid_request.
    for bad_body in [
        r#"{"limit":0}"#,
        r#"{"limit":101}"#,
        r#"{"limit":10,"extra":true}"#,
        "{bad json",
    ] {
        let (st, b) = post_redrive(address, Some(&write_a), Some(&unique("req")), bad_body).await;
        assert_eq!(st, 400, "body={bad_body} resp={b}");
        assert_eq!(
            serde_json::from_str::<ErrorEnvelope>(&b)
                .expect("400 json")
                .code(),
            ErrorEnvelope::INVALID_REQUEST
        );
    }

    // 4. Seed dead_letter rows in env_a (1 eligible, 1 expired > 3600s) and env_b (1 eligible).
    let db = OrionDb::new(pool.clone(), SystemClock, RandomIdGenerator);
    let task_a_ok = seed_cl_task(&db, &env_a, &unique("cl-a-ok")).await;
    let task_a_old = seed_cl_task(&db, &env_a, &unique("cl-a-old")).await;
    let task_b_ok = seed_cl_task(&db, &env_b, &unique("cl-b-ok")).await;

    sqlx::query(
        "UPDATE ci_callback_outbox
         SET state = 'dead_letter', attempt_count = 20
         WHERE task_id IN ($1, $2, $3)",
    )
    .bind(&task_a_ok)
    .bind(&task_a_old)
    .bind(&task_b_ok)
    .execute(&pool)
    .await
    .expect("mark dead_letter");

    // Backdate task_a_old beyond max_redrive_age_secs (3600s).
    sqlx::query(
        "UPDATE ci_callback_outbox
         SET created_at = NOW() - INTERVAL '7200 seconds'
         WHERE task_id = $1",
    )
    .bind(&task_a_old)
    .execute(&pool)
    .await
    .expect("backdate expired row");

    // Redrive env_a -> only task_a_ok becomes pending, task_a_old is counted in skipped_expired_count,
    // and env_b's dead_letter row remains untouched (strict cross-environment isolation).
    let (s_ok, b_ok) = post_redrive(
        address,
        Some(&write_a),
        Some(&unique("req")),
        r#"{"limit":50}"#,
    )
    .await;
    assert_eq!(s_ok, 200, "{b_ok}");
    let parsed: RedriveOutboxResponse = serde_json::from_str(&b_ok).expect("redrive resp");
    assert_eq!(parsed.redriven_count, 1);
    assert_eq!(parsed.skipped_expired_count, 1);

    let st_a_ok: (String, i32) =
        sqlx::query_as("SELECT state, attempt_count FROM ci_callback_outbox WHERE task_id = $1")
            .bind(&task_a_ok)
            .fetch_one(&pool)
            .await
            .expect("a_ok");
    assert_eq!(st_a_ok, ("pending".to_owned(), 0));

    let st_a_old: String =
        sqlx::query_scalar("SELECT state FROM ci_callback_outbox WHERE task_id = $1")
            .bind(&task_a_old)
            .fetch_one(&pool)
            .await
            .expect("a_old");
    assert_eq!(st_a_old, "dead_letter");

    let st_b_ok: String =
        sqlx::query_scalar("SELECT state FROM ci_callback_outbox WHERE task_id = $1")
            .bind(&task_b_ok)
            .fetch_one(&pool)
            .await
            .expect("b_ok");
    assert_eq!(st_b_ok, "dead_letter");

    server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn clb08_over_300s_outage_redrive_resigns_fresh_timestamp_and_delivers() {
    let _guard = TEST_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pg pool");
    orion_db::migrate(&pool).await.expect("migrate");
    clear_pending_outbox(&pool).await;

    let mock_state = StrictMockMega2 {
        secret: CALLBACK_SECRET.to_owned(),
        fail_with_503: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        recorded: Arc::new(Mutex::new(Vec::new())),
    };
    let (mock_addr, mock_handle) = spawn_strict_mock(mock_state.clone()).await;

    let env_id = unique("env-clb08-outage");
    let cl_link = unique("cl-outage-300s");
    let db = Arc::new(OrionDb::new(pool.clone(), SystemClock, RandomIdGenerator));
    let task_id = seed_cl_task(&db, &env_id, &cl_link).await;

    // 1. Initial delivery during outage hits 503 -> freezes `payload_json` and records original nonce/body.
    let cb_cfg = Mega2CallbackConfig::new(
        format!("http://{mock_addr}"),
        CALLBACK_SECRET.to_owned(),
        Some("http://127.0.0.1:7001".to_owned()),
        10,
        45,
        8,
        false,
    )
    .expect("cb cfg");
    let initial_dispatcher =
        CiCallbackDispatcher::new(Arc::clone(&db), cb_cfg.clone(), generate_lease_owner())
            .expect("dispatcher");
    assert_eq!(
        initial_dispatcher.dispatch_once().await.expect("initial"),
        1
    );

    let first_attempt = mock_state.recorded.lock().await[0].clone();

    // 2. Simulate > 300s outage (600s old row, still well within 7-day max_redrive_age) ending in dead_letter.
    sqlx::query(
        "UPDATE ci_callback_outbox
         SET state = 'dead_letter',
             attempt_count = 20,
             created_at = NOW() - INTERVAL '600 seconds',
             updated_at = NOW() - INTERVAL '400 seconds'
         WHERE task_id = $1",
    )
    .bind(&task_id)
    .execute(&pool)
    .await
    .expect("simulate >300s dead_letter");

    // 3. Outage ends: mock Mega2 now returns 200 OK (still enforcing strict ±300s skew & V2 signature).
    mock_state.fail_with_503.store(false, Ordering::SeqCst);

    // Start live orion_server with background dispatcher.
    let state = AppState::connect(&url, session.jwt_hmac_secret())
        .await
        .expect("app state")
        .with_mega2_callback(cb_cfg);
    let shutdown = state.shutdown().clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind server");
    let server_addr = listener.local_addr().expect("server addr");
    let server_handle = tokio::spawn(async move { orion_server::serve(listener, state).await });

    // Trigger redrive via HTTP endpoint (empty body uses default limit 50).
    let write_token = http_token(session.jwt_hmac_secret(), &env_id, "task.write");
    let (status, body) =
        post_redrive(server_addr, Some(&write_token), Some(&unique("req-rd")), "").await;
    assert_eq!(status, 200, "{body}");
    let redrive_resp: RedriveOutboxResponse = serde_json::from_str(&body).expect("redrive json");
    assert_eq!(redrive_resp.redriven_count, 1);
    assert_eq!(redrive_resp.skipped_expired_count, 0);

    // Wait for background dispatcher (woken by Notify) to deliver and converge row to `delivered`.
    let mut converged = false;
    for _ in 0..80 {
        let st: String =
            sqlx::query_scalar("SELECT state FROM ci_callback_outbox WHERE task_id = $1")
                .bind(&task_id)
                .fetch_one(&pool)
                .await
                .expect("state check");
        if st == "delivered" {
            converged = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        converged,
        "redriven outbox row did not converge to delivered"
    );

    // Verify redriven delivery preserved immutable nonce & frozen raw_body bytes while signing
    // with a fresh timestamp within ±300s of now!
    let hits = mock_state.recorded.lock().await.clone();
    assert_eq!(hits.len(), 2);
    let second_attempt = &hits[1];
    assert_eq!(second_attempt.cl_link, cl_link);
    assert_eq!(second_attempt.nonce, first_attempt.nonce);
    assert_eq!(second_attempt.raw_body, first_attempt.raw_body);
    assert_eq!(second_attempt.payload, first_attempt.payload);
    assert!((unix_now() - second_attempt.timestamp).abs() <= 300);

    shutdown.cancel();
    let serve_res = tokio::time::timeout(Duration::from_secs(5), server_handle)
        .await
        .expect("shutdown timeout")
        .expect("join server");
    assert!(serve_res.is_ok(), "serve error: {serve_res:?}");

    mock_handle.abort();
}
