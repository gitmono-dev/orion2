use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use orion_contracts::{
    ErrorEnvelope, JwtClaims, SERVER_HTTP_JWT_POLICY, SERVER_RUNNER_JWT_POLICY,
    WorkerSessionListResponse, WsMessage,
};
use orion_server::mega2_webhook::{
    INVALID_SIGNATURE_CODE, MEGA2_CL_WEBHOOK_PATH, Mega2ClWebhookResponse,
    compute_canonical_v2_signature, sha256_hex,
};
use orion_server::{AppState, Mega2WebhookConfig};
use orion_test_support::{InfraSession, encode_test_jwt};
use serde_json::json;
use tokio::sync::Barrier;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

const WEBHOOK_SECRET: &str = "orion2-clb06-test-mega2-webhook-secret-32b";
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
            sub: "service01".to_owned(),
            environment_id: environment_id.to_owned(),
            scope: scope.to_owned(),
            exp: now + 60,
            nbf: now,
            jti: unique("jti-http"),
        },
    )
    .expect("http jwt")
}

fn runner_token(secret: &str, environment_id: &str, worker_id: &str) -> String {
    let now = unix_now();
    encode_test_jwt(
        secret,
        &JwtClaims {
            iss: SERVER_RUNNER_JWT_POLICY.iss.to_owned(),
            aud: vec![SERVER_RUNNER_JWT_POLICY.aud.to_owned()],
            sub: worker_id.to_owned(),
            environment_id: environment_id.to_owned(),
            scope: "runner.connect".to_owned(),
            exp: now + 60,
            nbf: now,
            jti: unique("jti-runner"),
        },
    )
    .expect("runner jwt")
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

fn cl_payload_json(
    event: &str,
    cl_link: &str,
    status: &str,
    commit_sha: &str,
    head_revision: Option<i64>,
) -> String {
    let mut cl = json!({
        "id": 1001,
        "link": cl_link,
        "title": "Test CL",
        "author": { "name": "alice" },
        "status": status,
        "path": "/project/orion2",
        "base_branch": "main",
        "head_commit": commit_sha,
    });
    if let Some(rev) = head_revision {
        cl["head_revision"] = json!(rev);
    }
    json!({
        "mega_version": "0.44.0",
        "event": event,
        "timestamp": unix_now(),
        "cl": cl,
        "repository": {
            "path": "/project/orion2",
            "name": "orion2",
        }
    })
    .to_string()
}

async fn post_signed_webhook(
    address: SocketAddr,
    secret: &str,
    event_type: &str,
    event_id: &str,
    timestamp: i64,
    body: &str,
) -> (u16, String) {
    let ts_str = timestamp.to_string();
    let sig = compute_canonical_v2_signature(
        secret,
        "POST",
        MEGA2_CL_WEBHOOK_PATH,
        &ts_str,
        event_id,
        event_type,
        &sha256_hex(body.as_bytes()),
    );
    let headers = format!(
        "content-type: application/json\r\ncontent-length: {}\r\nx-mega-event: {}\r\nx-mega-event-id: {}\r\nx-mega-timestamp: {}\r\nx-mega-signature-v2: {}\r\n",
        body.len(),
        event_type,
        event_id,
        ts_str,
        sig
    );
    http_request(address, "POST", MEGA2_CL_WEBHOOK_PATH, &headers, body).await
}

async fn wait_for_live_worker(address: SocketAddr, read_token: &str, worker_id: &str) {
    let mut ok = false;
    for _ in 0..80 {
        let headers = format!(
            "authorization: Bearer {read_token}\r\nx-request-id: {}\r\n",
            unique("req-wstatus")
        );
        let (status, body) = http_request(address, "GET", "/v1/workers/status", &headers, "").await;
        assert_eq!(status, 200, "GET /v1/workers/status: {body}");
        let parsed: WorkerSessionListResponse = serde_json::from_str(&body).expect("worker status");
        if parsed
            .items
            .iter()
            .any(|item| item.worker_id == worker_id && item.status == "connected" && item.connected)
        {
            ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(ok, "worker {worker_id} did not become live before deadline");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn clb06_unconfigured_secret_returns_503_and_invalid_signatures_return_401() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pg pool");
    orion_db::migrate(&pool).await.expect("migrate");

    // 1. Unconfigured webhook secret -> 503 unavailable.
    let unconfigured_state = AppState::connect(&url, session.jwt_hmac_secret())
        .await
        .expect("unconfigured state");
    let (unconf_addr, unconf_server) = spawn_app(unconfigured_state).await;
    let body = cl_payload_json("cl.created", &unique("cl-unconf"), "open", SHA_A, Some(1));
    let (s503, b503) = post_signed_webhook(
        unconf_addr,
        WEBHOOK_SECRET,
        "cl.created",
        &unique("evt"),
        unix_now(),
        &body,
    )
    .await;
    assert_eq!(s503, 503, "{b503}");
    let err503: ErrorEnvelope = serde_json::from_str(&b503).expect("503 envelope");
    assert_eq!(err503.code(), ErrorEnvelope::UNAVAILABLE);
    unconf_server.abort();

    // 2. Configured webhook -> invalid / substituted / expired signatures return 401 invalid_signature.
    let env_id = unique("env-clb06-auth");
    let cl_link = unique("cl-auth");
    let cfg = Mega2WebhookConfig::new(
        WEBHOOK_SECRET.to_owned(),
        env_id.clone(),
        vec!["//app:server".to_owned()],
        300,
        Mega2WebhookConfig::MIN_REPLAY_RETENTION_SECS,
    )
    .expect("webhook config");
    let state = AppState::connect(&url, session.jwt_hmac_secret())
        .await
        .expect("state")
        .with_mega2_webhook(cfg);
    let (address, server) = spawn_app(state).await;

    let payload = cl_payload_json("cl.created", &cl_link, "open", SHA_A, Some(1));
    let now = unix_now();
    let event_id = unique("evt-auth");
    let valid_sig = compute_canonical_v2_signature(
        WEBHOOK_SECRET,
        "POST",
        MEGA2_CL_WEBHOOK_PATH,
        &now.to_string(),
        &event_id,
        "cl.created",
        &sha256_hex(payload.as_bytes()),
    );

    // Header substitution: valid signature computed for cl.created, but X-Mega-Event swapped to cl.updated.
    let substituted_headers = format!(
        "content-type: application/json\r\ncontent-length: {}\r\nx-mega-event: cl.updated\r\nx-mega-event-id: {}\r\nx-mega-timestamp: {}\r\nx-mega-signature-v2: {}\r\n",
        payload.len(),
        event_id,
        now,
        valid_sig
    );
    let (st_sub, body_sub) = http_request(
        address,
        "POST",
        MEGA2_CL_WEBHOOK_PATH,
        &substituted_headers,
        &payload,
    )
    .await;
    assert_eq!(st_sub, 401, "{body_sub}");
    assert_eq!(
        serde_json::from_str::<ErrorEnvelope>(&body_sub)
            .expect("401 json")
            .code(),
        INVALID_SIGNATURE_CODE
    );

    // Expired timestamp (> 300s old).
    let (st_exp, body_exp) = post_signed_webhook(
        address,
        WEBHOOK_SECRET,
        "cl.created",
        &unique("evt-exp"),
        now - 305,
        &payload,
    )
    .await;
    assert_eq!(st_exp, 401, "{body_exp}");
    assert_eq!(
        serde_json::from_str::<ErrorEnvelope>(&body_exp)
            .expect("401 exp json")
            .code(),
        INVALID_SIGNATURE_CODE
    );

    // Wrong secret.
    let (st_wrong, body_wrong) = post_signed_webhook(
        address,
        "wrong-secret-with-at-least-thirty-two-bytes",
        "cl.created",
        &unique("evt-wrong"),
        now,
        &payload,
    )
    .await;
    assert_eq!(st_wrong, 401, "{body_wrong}");
    assert_eq!(
        serde_json::from_str::<ErrorEnvelope>(&body_wrong)
            .expect("401 wrong json")
            .code(),
        INVALID_SIGNATURE_CODE
    );

    // Missing signature header.
    let missing_sig_headers = format!(
        "content-type: application/json\r\ncontent-length: {}\r\nx-mega-event: cl.created\r\nx-mega-event-id: {}\r\nx-mega-timestamp: {}\r\n",
        payload.len(),
        unique("evt-nosig"),
        now
    );
    let (st_nosig, body_nosig) = http_request(
        address,
        "POST",
        MEGA2_CL_WEBHOOK_PATH,
        &missing_sig_headers,
        &payload,
    )
    .await;
    assert_eq!(st_nosig, 401, "{body_nosig}");

    let task_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tasks WHERE environment_id = $1")
            .bind(&env_id)
            .fetch_one(&pool)
            .await
            .expect("task count");
    assert_eq!(task_count, 0);

    server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn clb06_ignored_replay_conflict_and_post_purge_ack_loss_redrive() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pg pool");
    orion_db::migrate(&pool).await.expect("migrate");

    let env_id = unique("env-clb06-replay");
    let cl_link = unique("cl-replay");
    let cfg = Mega2WebhookConfig::new(
        WEBHOOK_SECRET.to_owned(),
        env_id.clone(),
        vec!["//app:server".to_owned()],
        300,
        Mega2WebhookConfig::MIN_REPLAY_RETENTION_SECS,
    )
    .expect("cfg");
    let state = AppState::connect(&url, session.jwt_hmac_secret())
        .await
        .expect("state")
        .with_mega2_webhook(cfg);
    let (address, server) = spawn_app(state).await;

    // 1. Non-actionable events return 200 { action: "ignored" } with 0 tasks.
    for (ev, status, rev) in [
        ("cl.merged", "merged", Some(1)),
        ("cl.updated", "closed", Some(1)),
        ("cl.updated", "open", None),
        ("cl.updated", "open", Some(0)),
    ] {
        let p = cl_payload_json(ev, &cl_link, status, SHA_A, rev);
        let (st, b) = post_signed_webhook(
            address,
            WEBHOOK_SECRET,
            ev,
            &unique("evt-ign"),
            unix_now(),
            &p,
        )
        .await;
        assert_eq!(st, 200, "{b}");
        let parsed: Mega2ClWebhookResponse = serde_json::from_str(&b).expect("ignored json");
        assert_eq!(parsed.action, "ignored");
        assert_eq!(parsed.task_id, None);
    }

    // Ignored event must atomically reserve its event_id so a subsequent actionable event
    // reusing that same event_id is rejected with 409 conflict (zero task created).
    let reserved_ign_id = unique("evt-ign-reserve");
    let closed_body = cl_payload_json("cl.updated", &cl_link, "closed", SHA_A, Some(1));
    let (s_ign, b_ign) = post_signed_webhook(
        address,
        WEBHOOK_SECRET,
        "cl.updated",
        &reserved_ign_id,
        unix_now(),
        &closed_body,
    )
    .await;
    assert_eq!(s_ign, 200, "{b_ign}");
    let (s_ign_dup, b_ign_dup) = post_signed_webhook(
        address,
        WEBHOOK_SECRET,
        "cl.updated",
        &reserved_ign_id,
        unix_now(),
        &closed_body,
    )
    .await;
    assert_eq!(s_ign_dup, 200, "{b_ign_dup}");
    let open_reuse_body = cl_payload_json("cl.updated", &cl_link, "open", SHA_A, Some(1));
    let (s_ign_conf, b_ign_conf) = post_signed_webhook(
        address,
        WEBHOOK_SECRET,
        "cl.updated",
        &reserved_ign_id,
        unix_now(),
        &open_reuse_body,
    )
    .await;
    assert_eq!(s_ign_conf, 409, "{b_ign_conf}");
    assert_eq!(
        serde_json::from_str::<ErrorEnvelope>(&b_ign_conf)
            .expect("ignored reuse 409")
            .code(),
        ErrorEnvelope::CONFLICT
    );
    let zero_tasks_after_ignored: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tasks WHERE environment_id = $1")
            .bind(&env_id)
            .fetch_one(&pool)
            .await
            .expect("zero tasks");
    assert_eq!(zero_tasks_after_ignored, 0);

    // 2. Valid cl.created (rev 1) creates task bound to cl_head_revision=1 and ref_name=refs/cl/<link>.
    let ev1_id = unique("evt-rev1");
    let rev1_body = cl_payload_json("cl.created", &cl_link, "open", SHA_A, Some(1));
    let (s1, b1) = post_signed_webhook(
        address,
        WEBHOOK_SECRET,
        "cl.created",
        &ev1_id,
        unix_now(),
        &rev1_body,
    )
    .await;
    assert_eq!(s1, 200, "{b1}");
    let created: Mega2ClWebhookResponse = serde_json::from_str(&b1).expect("created json");
    assert_eq!(created.action, "created");
    let task_id = created.task_id.clone().expect("task_id");
    let attempt_id = created.attempt_id.clone().expect("attempt_id");
    assert_eq!(created.head_revision, Some(1));
    assert_eq!(created.accepted_head_revision, Some(1));

    let (stored_ref, stored_rev): (Option<String>, Option<i64>) =
        sqlx::query_as("SELECT ref_name, cl_head_revision FROM tasks WHERE task_id = $1")
            .bind(&task_id)
            .fetch_one(&pool)
            .await
            .expect("task metadata");
    assert_eq!(
        stored_ref.as_deref(),
        Some(format!("refs/cl/{cl_link}")).as_deref()
    );
    assert_eq!(stored_rev, Some(1));

    // 3. Exact replay of ev1_id returns 200 deduplicated with original task_id/attempt_id.
    let (s_dup, b_dup) = post_signed_webhook(
        address,
        WEBHOOK_SECRET,
        "cl.created",
        &ev1_id,
        unix_now(),
        &rev1_body,
    )
    .await;
    assert_eq!(s_dup, 200, "{b_dup}");
    let dup: Mega2ClWebhookResponse = serde_json::from_str(&b_dup).expect("dup json");
    assert_eq!(dup.action, "deduplicated");
    assert_eq!(dup.task_id.as_deref(), Some(task_id.as_str()));
    assert_eq!(dup.attempt_id.as_deref(), Some(attempt_id.as_str()));

    // 4. Conflicting replay (same ev1_id, different body — valid, syntactically malformed JSON,
    //    structurally invalid JSON, and invalid TaskSourceRef) must return 409 conflict (never masked as 400).
    let conflict_body = cl_payload_json("cl.created", &cl_link, "open", SHA_B, Some(1));
    for bad_replay_body in [
        conflict_body.as_str(),
        "{not valid json",
        r#"{"broken": true}"#,
        r#"{"event":"cl.created","cl":{"link":"../bad","status":"open","path":"relative","head_commit":"not-hex","head_revision":1}}"#,
    ] {
        let (s_conf, b_conf) = post_signed_webhook(
            address,
            WEBHOOK_SECRET,
            "cl.created",
            &ev1_id,
            unix_now(),
            bad_replay_body,
        )
        .await;
        assert_eq!(s_conf, 409, "body={bad_replay_body} resp={b_conf}");
        assert_eq!(
            serde_json::from_str::<ErrorEnvelope>(&b_conf)
                .expect("409 conflict json")
                .code(),
            ErrorEnvelope::CONFLICT
        );
    }

    // 5. Simulated replay-table expiry (DELETE webhook_replay_events) + ack-loss redrive of rev 1:
    //    Must still deduplicate via permanent tasks(environment_id, 'mega2-webhook', 'mega2-cl:{link}:rev:1')
    //    with zero duplicate tasks!
    sqlx::query("DELETE FROM webhook_replay_events WHERE environment_id = $1")
        .bind(&env_id)
        .execute(&pool)
        .await
        .expect("purge replay table");

    let (s_post_purge, b_post_purge) = post_signed_webhook(
        address,
        WEBHOOK_SECRET,
        "cl.created",
        &ev1_id,
        unix_now(),
        &rev1_body,
    )
    .await;
    assert_eq!(s_post_purge, 200, "{b_post_purge}");
    let post_purge: Mega2ClWebhookResponse =
        serde_json::from_str(&b_post_purge).expect("post-purge json");
    assert_eq!(post_purge.action, "deduplicated");
    assert_eq!(post_purge.task_id.as_deref(), Some(task_id.as_str()));
    assert_eq!(post_purge.attempt_id.as_deref(), Some(attempt_id.as_str()));

    let total_tasks_rev1: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tasks WHERE environment_id = $1")
            .bind(&env_id)
            .fetch_one(&pool)
            .await
            .expect("task count rev1");
    assert_eq!(total_tasks_rev1, 1);

    // 6. Advance head to rev 2, purge replay table again, and redeliver stale rev 1:
    //    Must return 200 ignored_stale_revision with 0 new tasks and rev 2 still accepted!
    let rev2_body = cl_payload_json("cl.updated", &cl_link, "open", SHA_B, Some(2));
    let (s2, b2) = post_signed_webhook(
        address,
        WEBHOOK_SECRET,
        "cl.updated",
        &unique("evt-rev2"),
        unix_now(),
        &rev2_body,
    )
    .await;
    assert_eq!(s2, 200, "{b2}");
    let rev2: Mega2ClWebhookResponse = serde_json::from_str(&b2).expect("rev2 json");
    assert_eq!(rev2.action, "created");
    let rev2_task_id = rev2.task_id.clone().expect("rev2 task_id");

    sqlx::query("DELETE FROM webhook_replay_events WHERE environment_id = $1")
        .bind(&env_id)
        .execute(&pool)
        .await
        .expect("purge replay table 2");

    let (s_stale_redrive, b_stale_redrive) = post_signed_webhook(
        address,
        WEBHOOK_SECRET,
        "cl.created",
        &ev1_id,
        unix_now(),
        &rev1_body,
    )
    .await;
    assert_eq!(s_stale_redrive, 200, "{b_stale_redrive}");
    let stale_redrive: Mega2ClWebhookResponse =
        serde_json::from_str(&b_stale_redrive).expect("stale redrive json");
    assert_eq!(stale_redrive.action, "ignored_stale_revision");
    assert_eq!(stale_redrive.head_revision, Some(1));
    assert_eq!(stale_redrive.accepted_head_revision, Some(2));

    let total_tasks_after: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tasks WHERE environment_id = $1")
            .bind(&env_id)
            .fetch_one(&pool)
            .await
            .expect("task count final");
    assert_eq!(total_tasks_after, 2);
    let rev2_status: String = sqlx::query_scalar("SELECT status FROM tasks WHERE task_id = $1")
        .bind(&rev2_task_id)
        .fetch_one(&pool)
        .await
        .expect("rev2 status");
    assert_eq!(rev2_status, "accepted");

    server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn clb06_out_of_order_b2_then_a1_and_aba_1_2_3_with_live_ws_cancel() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pg pool");
    orion_db::migrate(&pool).await.expect("migrate");

    let env_id = unique("env-clb06-order");
    let cfg = Mega2WebhookConfig::new(
        WEBHOOK_SECRET.to_owned(),
        env_id.clone(),
        vec!["//app:server".to_owned()],
        300,
        Mega2WebhookConfig::MIN_REPLAY_RETENTION_SECS,
    )
    .expect("cfg");
    let state = AppState::connect(&url, session.jwt_hmac_secret())
        .await
        .expect("state")
        .with_mega2_webhook(cfg);
    let (address, server) = spawn_app(state).await;

    // Part A: Out-of-order B(2) -> A(1) ignores A(1) and keeps B(2) untouched.
    let cl_ooo = unique("cl-ooo");
    let (sb, bb) = post_signed_webhook(
        address,
        WEBHOOK_SECRET,
        "cl.updated",
        &unique("evt-ooo-b2"),
        unix_now(),
        &cl_payload_json("cl.updated", &cl_ooo, "open", SHA_B, Some(2)),
    )
    .await;
    assert_eq!(sb, 200, "{bb}");
    let resp_b: Mega2ClWebhookResponse = serde_json::from_str(&bb).expect("b2 json");
    assert_eq!(resp_b.action, "created");
    let b_task_id = resp_b.task_id.expect("b task id");

    let (sa, ba) = post_signed_webhook(
        address,
        WEBHOOK_SECRET,
        "cl.created",
        &unique("evt-ooo-a1"),
        unix_now(),
        &cl_payload_json("cl.created", &cl_ooo, "open", SHA_A, Some(1)),
    )
    .await;
    assert_eq!(sa, 200, "{ba}");
    let resp_a: Mega2ClWebhookResponse = serde_json::from_str(&ba).expect("a1 json");
    assert_eq!(resp_a.action, "ignored_stale_revision");
    assert_eq!(resp_a.head_revision, Some(1));
    assert_eq!(resp_a.accepted_head_revision, Some(2));
    let b_status: String = sqlx::query_scalar("SELECT status FROM tasks WHERE task_id = $1")
        .bind(&b_task_id)
        .fetch_one(&pool)
        .await
        .expect("b status");
    assert_eq!(b_status, "accepted");
    let ooo_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tasks WHERE environment_id = $1 AND cl_link = $2")
            .bind(&env_id)
            .bind(&cl_ooo)
            .fetch_one(&pool)
            .await
            .expect("ooo count");
    assert_eq!(ooo_count, 1);

    // Part B: A(1) -> B(2) -> A(3) with a live connected WS worker verifying Cancel + Task push.
    let env_ws = unique("env-clb06-aba");
    let cl_aba = unique("cl-aba");
    let cfg_ws = Mega2WebhookConfig::new(
        WEBHOOK_SECRET.to_owned(),
        env_ws.clone(),
        vec!["//app:server".to_owned()],
        300,
        Mega2WebhookConfig::MIN_REPLAY_RETENTION_SECS,
    )
    .expect("cfg_ws");
    let state_ws = AppState::connect(&url, session.jwt_hmac_secret())
        .await
        .expect("state_ws")
        .with_mega2_webhook(cfg_ws);
    let (addr_ws, server_ws) = spawn_app(state_ws).await;

    let worker_id = unique("worker-aba");
    let read_tok = http_token(session.jwt_hmac_secret(), &env_ws, "task.read");
    let runner_jwt = runner_token(session.jwt_hmac_secret(), &env_ws, &worker_id);
    let mut ws_req = format!("ws://{addr_ws}/v1/workers")
        .into_client_request()
        .expect("ws req");
    ws_req.headers_mut().insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {runner_jwt}")).expect("auth"),
    );
    ws_req.headers_mut().insert(
        "x-request-id",
        HeaderValue::from_str(&unique("req-ws")).expect("req id"),
    );
    let (mut ws_stream, _) = tokio_tungstenite::connect_async(ws_req)
        .await
        .expect("ws connect");
    ws_stream
        .send(Message::Text(
            serde_json::to_string(&WsMessage::Register {
                namespace: "orion.v1".to_owned(),
                version: 1,
                worker_id: worker_id.clone(),
                environment_id: env_ws.clone(),
                hostname: "host-aba".to_owned(),
            })
            .expect("register json")
            .into(),
        ))
        .await
        .expect("send register");
    wait_for_live_worker(addr_ws, &read_tok, &worker_id).await;
    ws_stream
        .send(Message::Ping(b"aba-sync".to_vec().into()))
        .await
        .expect("ping");
    let pong = tokio::time::timeout(Duration::from_secs(5), ws_stream.next())
        .await
        .expect("pong timeout")
        .expect("open")
        .expect("pong frame");
    assert_eq!(pong, Message::Pong(b"aba-sync".to_vec().into()));

    // A(1) arrives -> worker receives WsMessage::Task for rev 1.
    let (s_a1, b_a1) = post_signed_webhook(
        addr_ws,
        WEBHOOK_SECRET,
        "cl.created",
        &unique("evt-aba-1"),
        unix_now(),
        &cl_payload_json("cl.created", &cl_aba, "open", SHA_A, Some(1)),
    )
    .await;
    assert_eq!(s_a1, 200, "{b_a1}");
    let r_a1: Mega2ClWebhookResponse = serde_json::from_str(&b_a1).expect("a1");
    let t1 = r_a1.task_id.expect("t1");

    let frame1 = tokio::time::timeout(Duration::from_secs(5), ws_stream.next())
        .await
        .expect("task1 timeout")
        .expect("open")
        .expect("frame1");
    let msg1: WsMessage = match frame1 {
        Message::Text(t) => serde_json::from_str(&t).expect("msg1"),
        other => panic!("unexpected frame1: {other:?}"),
    };
    match msg1 {
        WsMessage::Task {
            task_id, source, ..
        } => {
            assert_eq!(task_id, t1);
            assert_eq!(source.as_ref().and_then(|s| s.head_revision), Some(1));
        }
        other => panic!("expected Task for t1, got {other:?}"),
    }

    // B(2) arrives -> cancels t1 (live WS Cancel pushed) and dispatches t2!
    let (s_b2, b_b2) = post_signed_webhook(
        addr_ws,
        WEBHOOK_SECRET,
        "cl.updated",
        &unique("evt-aba-2"),
        unix_now(),
        &cl_payload_json("cl.updated", &cl_aba, "open", SHA_B, Some(2)),
    )
    .await;
    assert_eq!(s_b2, 200, "{b_b2}");
    let r_b2: Mega2ClWebhookResponse = serde_json::from_str(&b_b2).expect("b2");
    let t2 = r_b2.task_id.expect("t2");

    let mut saw_cancel_t1 = false;
    let mut saw_task_t2 = false;
    for _ in 0..2 {
        let f = tokio::time::timeout(Duration::from_secs(5), ws_stream.next())
            .await
            .expect("cancel/task2 timeout")
            .expect("open")
            .expect("frame");
        let msg: WsMessage = match f {
            Message::Text(t) => serde_json::from_str(&t).expect("ws msg"),
            other => panic!("unexpected frame: {other:?}"),
        };
        match msg {
            WsMessage::Cancel { task_id, .. } if task_id == t1 => saw_cancel_t1 = true,
            WsMessage::Task {
                task_id, source, ..
            } if task_id == t2 => {
                assert_eq!(source.as_ref().and_then(|s| s.head_revision), Some(2));
                saw_task_t2 = true;
            }
            other => panic!("unexpected ws message after B(2): {other:?}"),
        }
    }
    assert!(saw_cancel_t1 && saw_task_t2);

    // A(3) arrives (revert back to SHA_A with head_revision=3) -> accepted, cancels t2, dispatches t3!
    let (s_a3, b_a3) = post_signed_webhook(
        addr_ws,
        WEBHOOK_SECRET,
        "cl.updated",
        &unique("evt-aba-3"),
        unix_now(),
        &cl_payload_json("cl.updated", &cl_aba, "open", SHA_A, Some(3)),
    )
    .await;
    assert_eq!(s_a3, 200, "{b_a3}");
    let r_a3: Mega2ClWebhookResponse = serde_json::from_str(&b_a3).expect("a3");
    assert_eq!(r_a3.action, "created");
    assert_eq!(r_a3.head_revision, Some(3));
    assert_eq!(r_a3.accepted_head_revision, Some(3));
    let t3 = r_a3.task_id.expect("t3");

    let mut saw_cancel_t2 = false;
    let mut saw_task_t3 = false;
    for _ in 0..2 {
        let f = tokio::time::timeout(Duration::from_secs(5), ws_stream.next())
            .await
            .expect("cancel2/task3 timeout")
            .expect("open")
            .expect("frame");
        let msg: WsMessage = match f {
            Message::Text(t) => serde_json::from_str(&t).expect("ws msg"),
            other => panic!("unexpected frame after A(3): {other:?}"),
        };
        match msg {
            WsMessage::Cancel { task_id, .. } if task_id == t2 => saw_cancel_t2 = true,
            WsMessage::Task {
                task_id, source, ..
            } if task_id == t3 => {
                assert_eq!(source.as_ref().and_then(|s| s.head_revision), Some(3));
                assert_eq!(source.as_ref().map(|s| s.commit_sha.as_str()), Some(SHA_A));
                saw_task_t3 = true;
            }
            other => panic!("unexpected ws message after A(3): {other:?}"),
        }
    }
    assert!(saw_cancel_t2 && saw_task_t3);

    let t1_st: String = sqlx::query_scalar("SELECT status FROM tasks WHERE task_id = $1")
        .bind(&t1)
        .fetch_one(&pool)
        .await
        .expect("t1 status");
    let t2_st: String = sqlx::query_scalar("SELECT status FROM tasks WHERE task_id = $1")
        .bind(&t2)
        .fetch_one(&pool)
        .await
        .expect("t2 status");
    let t3_commit: String = sqlx::query_scalar("SELECT commit_sha FROM tasks WHERE task_id = $1")
        .bind(&t3)
        .fetch_one(&pool)
        .await
        .expect("t3 commit");
    assert_eq!(t1_st, "cancelled");
    assert_eq!(t2_st, "cancelled");
    assert_eq!(t3_commit, SHA_A);

    server.abort();
    server_ws.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn clb06_concurrent_same_cl_webhook_serialization() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pg pool");
    orion_db::migrate(&pool).await.expect("migrate");

    for round in 0..8 {
        let env_id = unique(&format!("env-clb06-conc-{round}"));
        let cl_link = unique(&format!("cl-conc-{round}"));
        let cfg = Mega2WebhookConfig::new(
            WEBHOOK_SECRET.to_owned(),
            env_id.clone(),
            vec!["//app:server".to_owned()],
            300,
            Mega2WebhookConfig::MIN_REPLAY_RETENTION_SECS,
        )
        .expect("cfg");
        let state = AppState::connect(&url, session.jwt_hmac_secret())
            .await
            .expect("state")
            .with_mega2_webhook(cfg);
        let (address, server) = spawn_app(state).await;

        let barrier = Arc::new(Barrier::new(2));
        let p1 = cl_payload_json("cl.created", &cl_link, "open", SHA_A, Some(1));
        let p2 = cl_payload_json("cl.updated", &cl_link, "open", SHA_B, Some(2));
        let now = unix_now();

        let (r1, r2) = tokio::join!(
            {
                let barrier = Arc::clone(&barrier);
                async move {
                    barrier.wait().await;
                    post_signed_webhook(
                        address,
                        WEBHOOK_SECRET,
                        "cl.created",
                        &unique("evt-r1"),
                        now,
                        &p1,
                    )
                    .await
                }
            },
            {
                let barrier = Arc::clone(&barrier);
                async move {
                    barrier.wait().await;
                    post_signed_webhook(
                        address,
                        WEBHOOK_SECRET,
                        "cl.updated",
                        &unique("evt-r2"),
                        now,
                        &p2,
                    )
                    .await
                }
            }
        );

        assert_eq!(r1.0, 200, "round {round} r1={}", r1.1);
        assert_eq!(r2.0, 200, "round {round} r2={}", r2.1);
        let parsed1: Mega2ClWebhookResponse = serde_json::from_str(&r1.1).expect("p1 json");
        let parsed2: Mega2ClWebhookResponse = serde_json::from_str(&r2.1).expect("p2 json");
        assert_eq!(parsed2.action, "created", "round {round}");
        assert!(
            matches!(
                parsed1.action.as_str(),
                "created" | "ignored_stale_revision"
            ),
            "round {round}: unexpected r1 action {}",
            parsed1.action
        );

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

        let active_rev1: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM tasks
             WHERE environment_id = $1 AND cl_link = $2 AND cl_head_revision = 1
               AND status IN ('accepted', 'running')",
        )
        .bind(&env_id)
        .bind(&cl_link)
        .fetch_one(&pool)
        .await
        .expect("active rev1");
        assert_eq!(active_rev1, 0, "round {round}");

        let active_rev2: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM tasks
             WHERE environment_id = $1 AND cl_link = $2 AND cl_head_revision = 2
               AND status = 'accepted'",
        )
        .bind(&env_id)
        .bind(&cl_link)
        .fetch_one(&pool)
        .await
        .expect("active rev2");
        assert_eq!(active_rev2, 1, "round {round}");

        server.abort();
    }
}
