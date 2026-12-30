use std::io::{BufRead, BufReader, Read, Write};
use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use orion_contracts::{
    ErrorEnvelope, JwtClaims, SERVER_HTTP_JWT_POLICY, TaskListResponse, TaskSourceRef,
};
use orion_db::{
    Clock, CompleteAttempt, OrionDb, RandomIdGenerator, RegisterSession, RetryTask, SubmitClTask,
    SubmitTask, SystemClock,
};
use orion_server::AppState;
use orion_test_support::{InfraSession, encode_test_jwt};

static TEST_LOCK: futures_util::lock::Mutex<()> = futures_util::lock::Mutex::new(());

fn unique(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    format!("{prefix}-{nanos}")
}

fn token(secret: &str, environment_id: &str, scope: &str) -> String {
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
        jti: unique("jti-tasklist"),
    };
    encode_test_jwt(secret, &claims).expect("service jwt")
}

async fn get_tasks_raw(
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
            "/v1/tasks".to_owned()
        } else {
            format!("/v1/tasks?{query}")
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
async fn list_tasks_filters_paginates_resolves_historical_attempt_and_isolates_envs() {
    let _guard = TEST_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pool");
    orion_db::migrate(&pool).await.expect("migrate");
    let db = OrionDb::new(pool, SystemClock, RandomIdGenerator);

    let env_a = unique("env-list-a");
    let env_b = unique("env-list-b");
    let sha_a1 = "1".repeat(40);
    let sha_a2 = "2".repeat(40);
    let sha_b1 = "3".repeat(40);

    // Task 1 in env_a: CL task that will fail attempt 1 and retry with attempt 2.
    let t1 = db
        .submit_cl_task_with_watermark(SubmitClTask {
            operation: Default::default(),
            environment_id: env_a.clone(),
            idempotency_key: unique("idem-t1"),
            targets: vec!["//app:one".to_owned()],
            source: TaskSourceRef {
                repo_path: "/project/alpha".to_owned(),
                commit_sha: sha_a1.clone(),
                cl_link: Some("cl-alpha-1".to_owned()),
                ref_name: Some("refs/cl/cl-alpha-1".to_owned()),
                head_revision: Some(1),
            },
            head_revision: 1,
            request_id: unique("req-t1"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("submit t1");

    // Claim & fail attempt 1, then retry to produce attempt 2 so attempt 1 becomes historical.
    db.register_session(RegisterSession {
        environment_id: env_a.clone(),
        worker_id: "worker-list-01".to_owned(),
        hostname: "worker-host".to_owned(),
        credential_id: unique("cred-list"),
        request_id: unique("req-reg"),
        actor: "service01".to_owned(),
    })
    .await
    .expect("register session");
    let now = SystemClock.now();
    let claim1 = db
        .claim_next_pending_attempt(&env_a, "worker-list-01", now)
        .await
        .expect("claim1")
        .expect("attempt1");
    assert_eq!(claim1.attempt_id, t1.attempt_id);
    db.ack_lease(&env_a, "worker-list-01", &claim1.lease_id, true, now)
        .await
        .expect("ack1");
    db.complete_attempt(CompleteAttempt {
        environment_id: env_a.clone(),
        worker_id: "worker-list-01".to_owned(),
        lease_id: claim1.lease_id.clone(),
        success: false,
        exit_code: Some(1),
        request_id: unique("req-comp1"),
        actor: "worker-list-01".to_owned(),
        now: SystemClock.now(),
    })
    .await
    .expect("fail attempt1");
    let retry1 = db
        .retry_task(RetryTask {
            environment_id: env_a.clone(),
            task_id: t1.task_id.clone(),
            idempotency_key: None,
            request_id: unique("req-retry1"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("retry t1");
    assert_ne!(retry1.attempt_id, t1.attempt_id);

    // Small sleep so created_at ordering is deterministic across t1, t2, t3.
    tokio::time::sleep(Duration::from_millis(15)).await;

    // Task 2 in env_a: different CL & repo_path.
    let t2 = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: env_a.clone(),
            idempotency_key: unique("idem-t2"),
            targets: vec!["//app:two".to_owned()],
            source: Some(TaskSourceRef {
                repo_path: "/project/beta".to_owned(),
                commit_sha: sha_a2.clone(),
                cl_link: Some("cl-beta-2".to_owned()),
                ref_name: Some("refs/cl/cl-beta-2".to_owned()),
                head_revision: Some(1),
            }),
            request_id: unique("req-t2"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("submit t2");

    tokio::time::sleep(Duration::from_millis(15)).await;

    // Task 3 in env_a: non-CL task.
    let t3 = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: env_a.clone(),
            idempotency_key: unique("idem-t3"),
            targets: vec!["//app:three".to_owned()],
            source: None,
            request_id: unique("req-t3"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("submit t3");

    // Task in env_b: must never leak into env_a queries.
    let tb = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: env_b.clone(),
            idempotency_key: unique("idem-tb"),
            targets: vec!["//app:other".to_owned()],
            source: Some(TaskSourceRef {
                repo_path: "/project/alpha".to_owned(),
                commit_sha: sha_b1.clone(),
                cl_link: Some("cl-alpha-1".to_owned()),
                ref_name: Some("refs/cl/cl-alpha-1".to_owned()),
                head_revision: Some(1),
            }),
            request_id: unique("req-tb"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("submit tb");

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

    let read_tok_a = token(session.jwt_hmac_secret(), &env_a, "task.read");
    let write_tok_a = token(session.jwt_hmac_secret(), &env_a, "task.write");

    // 1. Auth rejections: missing JWT & wrong scope -> 401.
    let (status, _) = get_tasks_raw(address, "", None, Some("req-nojwt")).await;
    assert_eq!(status, 401);
    let (status, _) = get_tasks_raw(address, "", Some(write_tok_a), Some("req-badscope")).await;
    assert_eq!(status, 401);

    // 2. Keyset pagination (limit=2 then cursor) in DESC order: t3, t2, t1.
    let (status, body) = get_tasks_raw(
        address,
        "limit=2",
        Some(read_tok_a.clone()),
        Some("req-page1"),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let page1: TaskListResponse = serde_json::from_str(&body).expect("page1 json");
    page1.validate().expect("page1 valid");
    assert_eq!(page1.items.len(), 2);
    assert_eq!(page1.items[0].task_id, t3.task_id);
    assert_eq!(page1.items[1].task_id, t2.task_id);
    assert!(page1.items[0].matched_attempt_id.is_none());
    let cursor = page1.next_cursor.expect("page1 next_cursor");

    let (status, body) = get_tasks_raw(
        address,
        &format!("limit=2&cursor={cursor}"),
        Some(read_tok_a.clone()),
        Some("req-page2"),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let page2: TaskListResponse = serde_json::from_str(&body).expect("page2 json");
    page2.validate().expect("page2 valid");
    assert_eq!(page2.items.len(), 1);
    assert_eq!(page2.items[0].task_id, t1.task_id);
    assert_eq!(page2.items[0].attempt_id, retry1.attempt_id);
    assert!(page2.next_cursor.is_none());

    // 3. Filters: cl_link, commit_sha, repo_path, status (and env_b isolation).
    let (status, body) = get_tasks_raw(
        address,
        "cl_link=cl-alpha-1",
        Some(read_tok_a.clone()),
        Some("req-cl"),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let by_cl: TaskListResponse = serde_json::from_str(&body).expect("by_cl");
    assert_eq!(by_cl.items.len(), 1);
    assert_eq!(by_cl.items[0].task_id, t1.task_id);

    let (status, body) = get_tasks_raw(
        address,
        &format!("commit_sha={sha_a2}&repo_path=/project/beta&status=pending"),
        Some(read_tok_a.clone()),
        Some("req-combo"),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let by_combo: TaskListResponse = serde_json::from_str(&body).expect("by_combo");
    assert_eq!(by_combo.items.len(), 1);
    assert_eq!(by_combo.items[0].task_id, t2.task_id);

    // 4. Historical attempt_id lookup after retry: old attempt 1 STILL resolves t1 + cl_link!
    let (status, body) = get_tasks_raw(
        address,
        &format!("attempt_id={}", t1.attempt_id),
        Some(read_tok_a.clone()),
        Some("req-hist"),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let by_hist: TaskListResponse = serde_json::from_str(&body).expect("by_hist");
    by_hist.validate().expect("by_hist valid");
    assert_eq!(by_hist.items.len(), 1);
    assert_eq!(by_hist.items[0].task_id, t1.task_id);
    assert_eq!(by_hist.items[0].attempt_id, retry1.attempt_id);
    assert_eq!(
        by_hist.items[0].matched_attempt_id.as_deref(),
        Some(t1.attempt_id.as_str())
    );
    assert_eq!(
        by_hist.items[0]
            .source
            .as_ref()
            .and_then(|s| s.cl_link.as_deref()),
        Some("cl-alpha-1")
    );

    // 5. Cross-environment attempt_id returns empty items.
    let (status, body) = get_tasks_raw(
        address,
        &format!("attempt_id={}", tb.attempt_id),
        Some(read_tok_a.clone()),
        Some("req-xenv"),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let by_other_env: TaskListResponse = serde_json::from_str(&body).expect("by_other_env");
    assert!(by_other_env.items.is_empty());

    // 6. Invalid query parameters fail closed with 400 invalid_request.
    for bad_query in [
        "limit=0",
        "limit=101",
        "limit=notanint",
        "cursor=malformed",
        "status=unknown_status",
        "commit_sha=not-a-sha",
        "repo_path=relative/path",
        "cl_link=../escape",
        "attempt_id=../escape",
        "unknown_param=1",
        "limit=0&limit=50",
        "cl_link=../escape&cl_link=cl-alpha-1",
    ] {
        let (status, body) = get_tasks_raw(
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
        let err: ErrorEnvelope = serde_json::from_str(&body).expect("error envelope");
        assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
    }

    server.abort();
}
