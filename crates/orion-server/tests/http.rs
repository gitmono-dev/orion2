use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use orion_contracts::{
    HealthResponse, JwtClaims, SERVER_HTTP_JWT_POLICY, TaskCreateRequest, TaskCreateResponse,
};
use orion_server::AppState;
use orion_test_support::{InfraSession, encode_test_jwt};

async fn app_state() -> AppState {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    AppState::connect(&url, session.jwt_hmac_secret())
        .await
        .expect("app state")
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

async fn request(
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
    .expect("request timeout")
    .expect("join client")
}

fn response_body(response: &str) -> &str {
    response.split_once("\r\n\r\n").expect("HTTP body").1
}

fn unique(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    format!("{prefix}{nanos}")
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

fn create_request(suffix: &str, environment_id: &str) -> (TaskCreateRequest, String, String) {
    (
        TaskCreateRequest {
            operation: Default::default(),
            namespace: "orion.v1".to_owned(),
            version: 1,
            environment_id: environment_id.to_owned(),
            targets: vec!["//app:server".to_owned()],
            source: None,
        },
        format!("req-{suffix}"),
        format!("idem-{suffix}"),
    )
}

async fn post_create(
    session: &InfraSession,
    token: &str,
    request_id: Option<&str>,
    idempotency_key: &str,
    body: &str,
) -> String {
    let request_id = request_id
        .map(|value| format!("x-request-id: {value}\r\n"))
        .unwrap_or_default();
    let headers = format!(
        "content-type: application/json\r\ncontent-length: {}\r\nauthorization: Bearer {}\r\n{}idempotency-key: {}\r\n",
        body.len(),
        token,
        request_id,
        idempotency_key
    );
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let state = AppState::connect(&url, session.jwt_hmac_secret())
        .await
        .expect("app state");
    let (address, server) = spawn_app(state).await;
    let response = request(address, "POST", "/v1/tasks", &headers, body).await;
    server.abort();
    response
}

async fn post_retry(
    session: &InfraSession,
    task_id: &str,
    token: &str,
    request_id: Option<&str>,
) -> String {
    let body = serde_json::to_string(&orion_contracts::RetryRequest::example())
        .expect("retry request JSON");
    post_retry_body(session, task_id, token, request_id, &body).await
}

async fn post_retry_body(
    session: &InfraSession,
    task_id: &str,
    token: &str,
    request_id: Option<&str>,
    body: &str,
) -> String {
    let request_id = request_id
        .map(|value| format!("x-request-id: {value}\r\n"))
        .unwrap_or_default();
    let headers = format!(
        "content-type: application/json\r\ncontent-length: {}\r\nauthorization: Bearer {}\r\n{}",
        body.len(),
        token,
        request_id
    );
    let path = format!("/v1/tasks/{task_id}/retry");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let state = AppState::connect(&url, session.jwt_hmac_secret())
        .await
        .expect("app state");
    let (address, server) = spawn_app(state).await;
    let response = request(address, "POST", &path, &headers, body).await;
    server.abort();
    response
}

fn response_error(response: &str) -> orion_contracts::ErrorEnvelope {
    let envelope: orion_contracts::ErrorEnvelope =
        serde_json::from_str(response_body(response)).expect("error JSON");
    envelope.validate().expect("valid error response");
    envelope
}

async fn seed_failed_task(
    pool: &sqlx::PgPool,
    environment_id: &str,
    suffix: &str,
) -> orion_db::SubmitTaskResult {
    let db = orion_db::OrionDb::new(
        pool.clone(),
        orion_db::SystemClock,
        orion_db::RandomIdGenerator,
    );
    let created = db
        .submit_task(orion_db::SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.to_owned(),
            idempotency_key: format!("idem-{suffix}"),
            targets: vec!["//app:server".to_owned()],
            source: None,
            request_id: format!("req-seed-{suffix}"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("seed task");
    sqlx::query("UPDATE tasks SET status = 'failed' WHERE task_id = $1")
        .bind(&created.task_id)
        .execute(pool)
        .await
        .expect("fail task");
    sqlx::query("UPDATE build_attempts SET status = 'failed' WHERE attempt_id = $1")
        .bind(&created.attempt_id)
        .execute(pool)
        .await
        .expect("fail attempt");
    created
}

async fn assert_retry_rejected_without_attempt(
    session: &InfraSession,
    pool: &sqlx::PgPool,
    task_id: &str,
    token: &str,
    request_id: Option<&str>,
    expected_status: &str,
) {
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM build_attempts WHERE task_id = $1")
        .bind(task_id)
        .fetch_one(pool)
        .await
        .expect("attempt count before rejection");
    let response = post_retry(session, task_id, token, request_id).await;
    assert!(response.starts_with(expected_status), "{response}");
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM build_attempts WHERE task_id = $1")
        .bind(task_id)
        .fetch_one(pool)
        .await
        .expect("attempt count after rejection");
    assert_eq!(after, before);
}

async fn fill_pending_cap(pool: &sqlx::PgPool, environment_id: &str, suffix: &str) {
    let db = orion_db::OrionDb::new(
        pool.clone(),
        orion_db::SystemClock,
        orion_db::RandomIdGenerator,
    );
    for index in 0..100 {
        db.submit_task(orion_db::SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.to_owned(),
            idempotency_key: format!("seed-{suffix}-{index}"),
            targets: vec!["//seed:target".to_owned()],
            source: None,
            request_id: format!("req-{suffix}-{index}"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("seed pending attempt");
    }
}

async fn assert_create_rejected_without_task(
    session: &InfraSession,
    pool: &sqlx::PgPool,
    jwt_environment_id: &str,
    body_environment_id: &str,
    scope: &str,
    include_request_id: bool,
    expected_status: &str,
) {
    let claims = valid_claims(body_environment_id, jwt_environment_id, scope);
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
    let (create, request_id, idempotency_key) =
        create_request(body_environment_id, body_environment_id);
    let body = serde_json::to_string(&create).expect("request JSON");
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks WHERE idempotency_key = $1")
        .bind(&idempotency_key)
        .fetch_one(pool)
        .await
        .expect("task count before rejection");
    let response = post_create(
        session,
        &token,
        include_request_id.then_some(request_id.as_str()),
        &idempotency_key,
        &body,
    )
    .await;
    assert!(response.starts_with(expected_status), "{response}");
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks WHERE idempotency_key = $1")
        .bind(&idempotency_key)
        .fetch_one(pool)
        .await
        .expect("task count after rejection");
    assert_eq!(after, before);
}

async fn post_create_headers(
    session: &InfraSession,
    authorization: Option<&str>,
    request_id: Option<&str>,
    idempotency_key: Option<&str>,
    create: &TaskCreateRequest,
) -> String {
    let body = serde_json::to_string(create).expect("request JSON");
    let authorization = authorization
        .map(|value| format!("authorization: {value}\r\n"))
        .unwrap_or_default();
    let request_id = request_id
        .map(|value| format!("x-request-id: {value}\r\n"))
        .unwrap_or_default();
    let idempotency_key = idempotency_key
        .map(|value| format!("idempotency-key: {value}\r\n"))
        .unwrap_or_default();
    let headers = format!(
        "content-type: application/json\r\ncontent-length: {}\r\n{}{}{}",
        body.len(),
        authorization,
        request_id,
        idempotency_key
    );
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let state = AppState::connect(&url, session.jwt_hmac_secret())
        .await
        .expect("app state");
    let (address, server) = spawn_app(state).await;
    let response = request(address, "POST", "/v1/tasks", &headers, &body).await;
    server.abort();
    response
}

async fn assert_raw_create_rejected_without_task(
    session: &InfraSession,
    pool: &sqlx::PgPool,
    authorization: Option<&str>,
    request_id: Option<&str>,
    create: &TaskCreateRequest,
    idempotency_key: &str,
    expected_status: &str,
) {
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks WHERE idempotency_key = $1")
        .bind(idempotency_key)
        .fetch_one(pool)
        .await
        .expect("task count before rejection");
    let response = post_create_headers(
        session,
        authorization,
        request_id,
        Some(idempotency_key),
        create,
    )
    .await;
    assert!(response.starts_with(expected_status), "{response}");
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks WHERE idempotency_key = $1")
        .bind(idempotency_key)
        .fetch_one(pool)
        .await
        .expect("task count after rejection");
    assert_eq!(after, before);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn health_is_public_and_returns_orion_v1_ok() {
    let (address, server) = spawn_app(app_state().await).await;
    let response = request(address, "GET", "/v1/health", "", "").await;
    server.abort();

    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    let health: HealthResponse =
        serde_json::from_str(response_body(&response)).expect("health JSON");
    health.validate().expect("valid health response");
    assert_eq!(health.status, "ok");
    assert_eq!(health.namespace, "orion.v1");
    assert_eq!(health.version, 1);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn create_inserts_task_attempt_and_audit() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("migrate pool");
    orion_db::migrate(&pool).await.expect("migrate");

    let suffix = unique("create");
    let environment_id = format!("env-{suffix}");
    let request_id = format!("req-{suffix}");
    let idempotency_key = format!("idem-{suffix}");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_secs() as i64;
    let claims = JwtClaims {
        iss: SERVER_HTTP_JWT_POLICY.iss.to_owned(),
        aud: vec![SERVER_HTTP_JWT_POLICY.aud.to_owned()],
        sub: "service01".to_owned(),
        environment_id: environment_id.clone(),
        scope: "task.write".to_owned(),
        exp: now + 60,
        nbf: now,
        jti: format!("jti-{suffix}"),
    };
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
    let create = TaskCreateRequest {
        operation: Default::default(),
        namespace: "orion.v1".to_owned(),
        version: 1,
        environment_id: environment_id.clone(),
        targets: vec!["//app:server".to_owned()],
        source: None,
    };
    let body = serde_json::to_string(&create).expect("request JSON");
    let headers = format!(
        "content-type: application/json\r\ncontent-length: {}\r\nauthorization: Bearer {}\r\nx-request-id: {}\r\nidempotency-key: {}\r\n",
        body.len(),
        token,
        request_id,
        idempotency_key
    );
    let (address, server) = spawn_app(app_state().await).await;
    let response = request(address, "POST", "/v1/tasks", &headers, &body).await;
    server.abort();

    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    let created: TaskCreateResponse =
        serde_json::from_str(response_body(&response)).expect("create JSON");
    created.validate().expect("valid create response");
    assert_eq!(created.status, "accepted");
    assert_eq!(created.namespace, "orion.v1");
    assert_eq!(created.version, 1);

    let task_status: String = sqlx::query_scalar("SELECT status FROM tasks WHERE task_id = $1")
        .bind(&created.task_id)
        .fetch_one(&pool)
        .await
        .expect("task row");
    assert_eq!(task_status, "accepted");
    let attempt_status: String =
        sqlx::query_scalar("SELECT status FROM build_attempts WHERE attempt_id = $1")
            .bind(&created.attempt_id)
            .fetch_one(&pool)
            .await
            .expect("attempt row");
    assert_eq!(attempt_status, "pending");
    let audit: (String, String) = sqlx::query_as(
        "SELECT request_id, actor FROM audit_events WHERE action = 'task.submit' AND resource_id = $1",
    )
    .bind(&created.task_id)
    .fetch_one(&pool)
    .await
    .expect("audit row");
    assert_eq!(audit.0, request_id);
    assert_eq!(audit.1, claims.sub);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn create_rejects_oversized_body_without_inserting_task() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("migrate pool");
    orion_db::migrate(&pool).await.expect("migrate");

    let suffix = unique("oversize");
    let environment_id = format!("env-{suffix}");
    let idempotency_key = format!("idem-{suffix}");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_secs() as i64;
    let claims = JwtClaims {
        iss: SERVER_HTTP_JWT_POLICY.iss.to_owned(),
        aud: vec![SERVER_HTTP_JWT_POLICY.aud.to_owned()],
        sub: "service01".to_owned(),
        environment_id: environment_id.clone(),
        scope: "task.write".to_owned(),
        exp: now + 60,
        nbf: now,
        jti: format!("jti-{suffix}"),
    };
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
    let create = TaskCreateRequest {
        operation: Default::default(),
        namespace: "orion.v1".to_owned(),
        version: 1,
        environment_id,
        targets: vec!["//app:server".to_owned()],
        source: None,
    };
    let body = format!(
        "{}{}",
        serde_json::to_string(&create).expect("request JSON"),
        " ".repeat(65537)
    );
    let headers = format!(
        "content-type: application/json\r\ncontent-length: {}\r\nauthorization: Bearer {}\r\nx-request-id: req-{suffix}\r\nidempotency-key: {idempotency_key}\r\n",
        body.len(),
        token
    );
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks WHERE idempotency_key = $1")
        .bind(&idempotency_key)
        .fetch_one(&pool)
        .await
        .expect("task count before request");
    let (address, server) = spawn_app(app_state().await).await;
    let response = request(address, "POST", "/v1/tasks", &headers, &body).await;
    server.abort();

    assert!(
        response.starts_with("HTTP/1.1 400 Bad Request"),
        "{response}"
    );
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks WHERE idempotency_key = $1")
        .bind(&idempotency_key)
        .fetch_one(&pool)
        .await
        .expect("task count after request");
    assert_eq!(after, before);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn create_missing_request_id_has_invalid_request_envelope() {
    let session = InfraSession::from_env().expect("test infra");
    let suffix = unique("missing-request-id");
    let environment_id = format!("env-{suffix}");
    let claims = valid_claims(&suffix, &environment_id, "task.write");
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
    let (create, _, idempotency_key) = create_request(&suffix, &environment_id);
    let body = serde_json::to_string(&create).expect("request JSON");

    let response = post_create(&session, &token, None, &idempotency_key, &body).await;

    assert!(
        response.starts_with("HTTP/1.1 400 Bad Request"),
        "{response}"
    );
    let envelope = response_error(&response);
    assert_eq!(envelope.code(), "invalid_request");
    assert_eq!(envelope.error.request_id, None);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn create_wrong_scope_has_invalid_jwt_envelope_with_request_id() {
    let session = InfraSession::from_env().expect("test infra");
    let suffix = unique("wrong-scope-envelope");
    let environment_id = format!("env-{suffix}");
    let claims = valid_claims(&suffix, &environment_id, "task.read");
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
    let (create, request_id, idempotency_key) = create_request(&suffix, &environment_id);
    let body = serde_json::to_string(&create).expect("request JSON");

    let response = post_create(&session, &token, Some(&request_id), &idempotency_key, &body).await;

    assert!(
        response.starts_with("HTTP/1.1 401 Unauthorized"),
        "{response}"
    );
    let envelope = response_error(&response);
    assert_eq!(envelope.code(), "invalid_jwt");
    assert_eq!(
        envelope.error.request_id.as_deref(),
        Some(request_id.as_str())
    );
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn create_cap_rejection_has_unavailable_envelope() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("migrate pool");
    orion_db::migrate(&pool).await.expect("migrate");
    let suffix = unique("cap-envelope");
    let environment_id = format!("env-{suffix}");
    fill_pending_cap(&pool, &environment_id, &suffix).await;
    let claims = valid_claims(&suffix, &environment_id, "task.write");
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
    let (create, request_id, idempotency_key) = create_request(&suffix, &environment_id);
    let body = serde_json::to_string(&create).expect("request JSON");

    let response = post_create(&session, &token, Some(&request_id), &idempotency_key, &body).await;

    assert!(
        response.starts_with("HTTP/1.1 503 Service Unavailable"),
        "{response}"
    );
    let envelope = response_error(&response);
    assert_eq!(envelope.code(), "unavailable");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn create_rejection_mappings_do_not_insert_tasks() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("migrate pool");
    orion_db::migrate(&pool).await.expect("migrate");

    for (prefix, scope, include_request_id, expected_status) in [
        (
            "scope-rejection",
            "task.read",
            true,
            "HTTP/1.1 401 Unauthorized",
        ),
        (
            "header-rejection",
            "task.write",
            false,
            "HTTP/1.1 400 Bad Request",
        ),
    ] {
        let suffix = unique(prefix);
        let environment_id = format!("env-{suffix}");
        assert_create_rejected_without_task(
            &session,
            &pool,
            &environment_id,
            &environment_id,
            scope,
            include_request_id,
            expected_status,
        )
        .await;
    }

    let suffix = unique("environment-rejection");
    let environment_id = format!("env-{suffix}");
    let other_environment_id = format!("env-other-{suffix}");
    assert_create_rejected_without_task(
        &session,
        &pool,
        &environment_id,
        &other_environment_id,
        "task.write",
        true,
        "HTTP/1.1 404 Not Found",
    )
    .await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn create_cap_503_does_not_insert_task() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("migrate pool");
    orion_db::migrate(&pool).await.expect("migrate");
    let suffix = unique("cap-rejection");
    let environment_id = format!("env-{suffix}");
    fill_pending_cap(&pool, &environment_id, &suffix).await;

    assert_create_rejected_without_task(
        &session,
        &pool,
        &environment_id,
        &environment_id,
        "task.write",
        true,
        "HTTP/1.1 503 Service Unavailable",
    )
    .await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn create_missing_and_malformed_bearer_do_not_insert_tasks() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("migrate pool");
    orion_db::migrate(&pool).await.expect("migrate");

    for (prefix, authorization) in [
        ("missing-bearer", None),
        ("malformed-bearer", Some("Bearer not-a-compact-jws")),
    ] {
        let suffix = unique(prefix);
        let environment_id = format!("env-{suffix}");
        let (create, request_id, idempotency_key) = create_request(&suffix, &environment_id);
        assert_raw_create_rejected_without_task(
            &session,
            &pool,
            authorization,
            Some(&request_id),
            &create,
            &idempotency_key,
            "HTTP/1.1 401 Unauthorized",
        )
        .await;
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn create_excessive_ttl_and_invalid_request_id_do_not_insert_tasks() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("migrate pool");
    orion_db::migrate(&pool).await.expect("migrate");

    let suffix = unique("excessive-ttl");
    let environment_id = format!("env-{suffix}");
    let mut claims = valid_claims(&suffix, &environment_id, "task.write");
    claims.exp = claims.nbf + 901;
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
    let authorization = format!("Bearer {token}");
    let (create, request_id, idempotency_key) = create_request(&suffix, &environment_id);
    assert_raw_create_rejected_without_task(
        &session,
        &pool,
        Some(&authorization),
        Some(&request_id),
        &create,
        &idempotency_key,
        "HTTP/1.1 401 Unauthorized",
    )
    .await;

    let suffix = unique("invalid-request-id");
    let environment_id = format!("env-{suffix}");
    let claims = valid_claims(&suffix, &environment_id, "task.write");
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
    let authorization = format!("Bearer {token}");
    let (create, _, idempotency_key) = create_request(&suffix, &environment_id);
    assert_raw_create_rejected_without_task(
        &session,
        &pool,
        Some(&authorization),
        Some("invalid..request"),
        &create,
        &idempotency_key,
        "HTTP/1.1 400 Bad Request",
    )
    .await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn create_invalid_jwt_id_claims_do_not_insert_tasks() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("migrate pool");
    orion_db::migrate(&pool).await.expect("migrate");

    for (prefix, invalid_environment) in [
        ("invalid-environment-claim", true),
        ("invalid-jti-claim", false),
    ] {
        let suffix = unique(prefix);
        let environment_id = format!("env-{suffix}");
        let mut claims = valid_claims(&suffix, &environment_id, "task.write");
        if invalid_environment {
            claims.environment_id = "env:invalid".to_owned();
        } else {
            claims.jti = "jti:invalid".to_owned();
        }
        let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
        let authorization = format!("Bearer {token}");
        let (create, request_id, idempotency_key) = create_request(&suffix, &environment_id);
        assert_raw_create_rejected_without_task(
            &session,
            &pool,
            Some(&authorization),
            Some(&request_id),
            &create,
            &idempotency_key,
            "HTTP/1.1 401 Unauthorized",
        )
        .await;
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn create_invalid_signature_algorithm_issuer_and_audience_do_not_insert_tasks() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("migrate pool");
    orion_db::migrate(&pool).await.expect("migrate");

    for prefix in ["wrong-signature", "wrong-alg", "wrong-iss", "wrong-aud"] {
        let suffix = unique(prefix);
        let environment_id = format!("env-{suffix}");
        let mut claims = valid_claims(&suffix, &environment_id, "task.write");
        let token = match prefix {
            "wrong-signature" => {
                encode_test_jwt("orion-test-wrong-secret-012345678901234567890", &claims)
                    .expect("wrongly signed jwt")
            }
            "wrong-alg" => jsonwebtoken::encode(
                &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS384),
                &claims,
                &jsonwebtoken::EncodingKey::from_secret(session.jwt_hmac_secret().as_bytes()),
            )
            .expect("HS384 jwt"),
            "wrong-iss" => {
                claims.iss = "https://orion.test/wrong-issuer".to_owned();
                encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt")
            }
            "wrong-aud" => {
                claims.aud = vec!["orion.v1.wrong-audience".to_owned()];
                encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt")
            }
            _ => unreachable!(),
        };
        let authorization = format!("Bearer {token}");
        let (create, request_id, idempotency_key) = create_request(&suffix, &environment_id);
        assert_raw_create_rejected_without_task(
            &session,
            &pool,
            Some(&authorization),
            Some(&request_id),
            &create,
            &idempotency_key,
            "HTTP/1.1 401 Unauthorized",
        )
        .await;
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn create_invalid_jwt_time_and_subject_do_not_insert_tasks() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("migrate pool");
    orion_db::migrate(&pool).await.expect("migrate");

    for prefix in ["expired", "future-nbf", "colon-sub"] {
        let suffix = unique(prefix);
        let environment_id = format!("env-{suffix}");
        let mut claims = valid_claims(&suffix, &environment_id, "task.write");
        match prefix {
            "expired" => claims.exp = claims.nbf,
            "future-nbf" => {
                claims.nbf += 60;
                claims.exp += 60;
            }
            "colon-sub" => claims.sub = "service:worker01".to_owned(),
            _ => unreachable!(),
        }
        let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
        let authorization = format!("Bearer {token}");
        let (create, request_id, idempotency_key) = create_request(&suffix, &environment_id);
        assert_raw_create_rejected_without_task(
            &session,
            &pool,
            Some(&authorization),
            Some(&request_id),
            &create,
            &idempotency_key,
            "HTTP/1.1 401 Unauthorized",
        )
        .await;
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn create_missing_and_invalid_idempotency_key_do_not_insert_tasks() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("migrate pool");
    orion_db::migrate(&pool).await.expect("migrate");

    for (prefix, idempotency_key) in [
        ("missing-idempotency-key", None),
        ("invalid-idempotency-key", Some("bad..key")),
    ] {
        let suffix = unique(prefix);
        let environment_id = format!("env-{suffix}");
        let claims = valid_claims(&suffix, &environment_id, "task.write");
        let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
        let authorization = format!("Bearer {token}");
        let (create, request_id, _) = create_request(&suffix, &environment_id);
        let before: i64 =
            sqlx::query_scalar("SELECT count(*) FROM tasks WHERE environment_id = $1")
                .bind(&environment_id)
                .fetch_one(&pool)
                .await
                .expect("task count before request");
        let response = post_create_headers(
            &session,
            Some(&authorization),
            Some(&request_id),
            idempotency_key,
            &create,
        )
        .await;
        assert!(
            response.starts_with("HTTP/1.1 400 Bad Request"),
            "{response}"
        );
        let after: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks WHERE environment_id = $1")
            .bind(&environment_id)
            .fetch_one(&pool)
            .await
            .expect("task count after request");
        assert_eq!(after, before);
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn create_idempotency_replay_and_conflict_keep_one_task() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("migrate pool");
    orion_db::migrate(&pool).await.expect("migrate");
    let suffix = unique("idempotency-replay");
    let environment_id = format!("env-{suffix}");
    let claims = valid_claims(&suffix, &environment_id, "task.write");
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
    let (mut create, request_id, idempotency_key) = create_request(&suffix, &environment_id);
    let body = serde_json::to_string(&create).expect("request JSON");

    let first = post_create(&session, &token, Some(&request_id), &idempotency_key, &body).await;
    assert!(first.starts_with("HTTP/1.1 200 OK"), "{first}");
    let replay = post_create(&session, &token, Some(&request_id), &idempotency_key, &body).await;
    assert!(replay.starts_with("HTTP/1.1 200 OK"), "{replay}");
    assert_eq!(response_body(&first), response_body(&replay));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks WHERE idempotency_key = $1")
        .bind(&idempotency_key)
        .fetch_one(&pool)
        .await
        .expect("task count after replay");
    assert_eq!(count, 1);

    create.targets = vec!["//app:different".to_owned()];
    let body = serde_json::to_string(&create).expect("different request JSON");
    let conflict = post_create(&session, &token, Some(&request_id), &idempotency_key, &body).await;
    assert!(conflict.starts_with("HTTP/1.1 409 Conflict"), "{conflict}");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks WHERE idempotency_key = $1")
        .bind(&idempotency_key)
        .fetch_one(&pool)
        .await
        .expect("task count after conflict");
    assert_eq!(count, 1);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn get_task_returns_latest_attempt_canonical_targets_and_task_timestamps() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("migrate pool");
    orion_db::migrate(&pool).await.expect("migrate");
    let suffix = unique("get-task");
    let environment_id = format!("env-{suffix}");
    let claims = valid_claims(&suffix, &environment_id, "task.write");
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
    let (mut create, request_id, idempotency_key) = create_request(&suffix, &environment_id);
    create.targets = vec![
        "//app:server".to_owned(),
        "//app:lib".to_owned(),
        "//app:server".to_owned(),
    ];
    let body = serde_json::to_string(&create).expect("request JSON");
    let created_response =
        post_create(&session, &token, Some(&request_id), &idempotency_key, &body).await;
    assert!(
        created_response.starts_with("HTTP/1.1 200 OK"),
        "{created_response}"
    );
    let created: TaskCreateResponse =
        serde_json::from_str(response_body(&created_response)).expect("create JSON");

    sqlx::query(
        "UPDATE build_attempts
         SET status = 'failed', completed_at = NOW(), updated_at = NOW()
         WHERE attempt_id = $1",
    )
    .bind(&created.attempt_id)
    .execute(&pool)
    .await
    .expect("fail first attempt");
    sqlx::query("UPDATE tasks SET status = 'failed', updated_at = NOW() WHERE task_id = $1")
        .bind(&created.task_id)
        .execute(&pool)
        .await
        .expect("fail task");
    let db = orion_db::OrionDb::new(
        pool.clone(),
        orion_db::SystemClock,
        orion_db::RandomIdGenerator,
    );
    db.retry_task(orion_db::RetryTask {
        environment_id: environment_id.clone(),
        task_id: created.task_id.clone(),
        idempotency_key: None,
        request_id: format!("req-retry-{suffix}"),
        actor: "service01".to_owned(),
    })
    .await
    .expect("seed second attempt");
    let task = db
        .get_task(&environment_id, &created.task_id)
        .await
        .expect("task record");
    let attempt = db
        .get_latest_attempt(&environment_id, &created.task_id)
        .await
        .expect("latest attempt");
    assert_ne!(attempt.attempt_id, created.attempt_id);

    let read_claims = valid_claims(&format!("read-{suffix}"), &environment_id, "task.read");
    let read_token = encode_test_jwt(session.jwt_hmac_secret(), &read_claims).expect("read jwt");
    let headers =
        format!("authorization: Bearer {read_token}\r\nx-request-id: req-read-{suffix}\r\n");
    let path = format!("/v1/tasks/{}", created.task_id);
    let (address, server) = spawn_app(app_state().await).await;
    let response = request(address, "GET", &path, &headers, "").await;
    server.abort();

    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    let fetched: orion_contracts::TaskGetResponse =
        serde_json::from_str(response_body(&response)).expect("get JSON");
    fetched.validate().expect("valid get response");
    assert_eq!(fetched.task_id, created.task_id);
    assert_eq!(fetched.attempt_id, attempt.attempt_id);
    assert_eq!(fetched.status, attempt.status);
    assert_eq!(
        fetched.targets,
        vec!["//app:server".to_owned(), "//app:lib".to_owned()]
    );
    assert_eq!(fetched.namespace, "orion.v1");
    assert_eq!(fetched.version, 1);
    assert_eq!(fetched.created_at, task.created_at.to_rfc3339());
    assert_eq!(fetched.updated_at, task.updated_at.to_rfc3339());
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn get_task_rejects_wrong_scope_environment_and_request_id() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("migrate pool");
    orion_db::migrate(&pool).await.expect("migrate");
    let db = orion_db::OrionDb::new(pool, orion_db::SystemClock, orion_db::RandomIdGenerator);
    let suffix = unique("get-rejections");
    let environment_id = format!("env-{suffix}");
    let other_environment_id = format!("env-other-{suffix}");
    let created = db
        .submit_task(orion_db::SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.clone(),
            idempotency_key: format!("idem-{suffix}"),
            targets: vec!["//app:server".to_owned()],
            source: None,
            request_id: format!("req-{suffix}"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("seed task");
    let path = format!("/v1/tasks/{}", created.task_id);

    for (prefix, scope, cross_environment, request_id_kind, expected_status) in [
        (
            "wrong-scope",
            "log.read",
            false,
            0,
            "HTTP/1.1 401 Unauthorized",
        ),
        (
            "cross-environment",
            "task.read",
            true,
            0,
            "HTTP/1.1 404 Not Found",
        ),
        (
            "missing-request-id",
            "task.read",
            false,
            1,
            "HTTP/1.1 400 Bad Request",
        ),
        (
            "invalid-request-id",
            "task.read",
            false,
            2,
            "HTTP/1.1 400 Bad Request",
        ),
    ] {
        let claims = valid_claims(
            &format!("{prefix}-{suffix}"),
            if cross_environment {
                &other_environment_id
            } else {
                &environment_id
            },
            scope,
        );
        let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
        let request_id = match request_id_kind {
            0 => format!("x-request-id: req-{prefix}-{suffix}\r\n"),
            1 => String::new(),
            2 => "x-request-id: bad..request\r\n".to_owned(),
            _ => unreachable!(),
        };
        let headers = format!("authorization: Bearer {token}\r\n{request_id}");
        let (address, server) = spawn_app(app_state().await).await;
        let response = request(address, "GET", &path, &headers, "").await;
        server.abort();
        assert!(response.starts_with(expected_status), "{response}");
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn retry_enforces_failed_status_and_creates_audited_attempt() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("migrate pool");
    orion_db::migrate(&pool).await.expect("migrate");
    let db = orion_db::OrionDb::new(
        pool.clone(),
        orion_db::SystemClock,
        orion_db::RandomIdGenerator,
    );
    let suffix = unique("http-retry");
    let environment_id = format!("env-{suffix}");
    let created = db
        .submit_task(orion_db::SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.clone(),
            idempotency_key: format!("idem-{suffix}"),
            targets: vec!["//app:server".to_owned()],
            source: None,
            request_id: format!("req-seed-{suffix}"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("seed task");
    let claims = valid_claims(&suffix, &environment_id, "task.write");
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
    let request_id = format!("req-retry-{suffix}");

    let response = post_retry(&session, &created.task_id, &token, Some(&request_id)).await;
    assert!(response.starts_with("HTTP/1.1 409 Conflict"), "{response}");
    sqlx::query("UPDATE tasks SET status = 'failed' WHERE task_id = $1")
        .bind(&created.task_id)
        .execute(&pool)
        .await
        .expect("fail task only");
    let response = post_retry(&session, &created.task_id, &token, Some(&request_id)).await;
    assert!(response.starts_with("HTTP/1.1 409 Conflict"), "{response}");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM build_attempts WHERE task_id = $1")
        .bind(&created.task_id)
        .fetch_one(&pool)
        .await
        .expect("attempt count after conflicts");
    assert_eq!(count, 1);

    sqlx::query("UPDATE build_attempts SET status = 'failed' WHERE attempt_id = $1")
        .bind(&created.attempt_id)
        .execute(&pool)
        .await
        .expect("fail latest attempt");
    let response = post_retry(&session, &created.task_id, &token, Some(&request_id)).await;
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    let retried: orion_contracts::RetryResponse =
        serde_json::from_str(response_body(&response)).expect("retry JSON");
    retried.validate().expect("valid retry response");
    assert_eq!(retried.namespace, "orion.v1");
    assert_eq!(retried.version, 1);
    assert_eq!(retried.status, "accepted");
    assert_eq!(retried.task_id, created.task_id);
    assert_ne!(retried.attempt_id, created.attempt_id);
    let (attempt_task_id, attempt_status): (String, String) =
        sqlx::query_as("SELECT task_id, status FROM build_attempts WHERE attempt_id = $1")
            .bind(&retried.attempt_id)
            .fetch_one(&pool)
            .await
            .expect("newly inserted attempt");
    assert_eq!(attempt_task_id, created.task_id);
    assert_eq!(attempt_status, "pending");
    let audit: (String, String) = sqlx::query_as(
        "SELECT request_id, actor FROM audit_events WHERE action = 'task.retry' AND resource_id = $1",
    )
    .bind(&created.task_id)
    .fetch_one(&pool)
    .await
    .expect("retry audit");
    assert_eq!(audit.0, request_id);
    assert_eq!(audit.1, claims.sub);

    let response = post_retry(&session, &created.task_id, &token, None).await;
    assert!(
        response.starts_with("HTTP/1.1 400 Bad Request"),
        "{response}"
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM build_attempts WHERE task_id = $1")
        .bind(&created.task_id)
        .fetch_one(&pool)
        .await
        .expect("attempt count after missing request id");
    assert_eq!(count, 2);

    let wrong_claims = valid_claims(&format!("scope-{suffix}"), &environment_id, "log.read");
    let wrong_token = encode_test_jwt(session.jwt_hmac_secret(), &wrong_claims).expect("jwt");
    let response = post_retry(&session, &created.task_id, &wrong_token, Some(&request_id)).await;
    assert!(
        response.starts_with("HTTP/1.1 401 Unauthorized"),
        "{response}"
    );
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn create_and_retry_validate_dto_before_writing() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("migrate pool");
    orion_db::migrate(&pool).await.expect("migrate");

    for wrong_namespace in [true, false] {
        let suffix = unique(if wrong_namespace {
            "create-namespace"
        } else {
            "create-version"
        });
        let environment_id = format!("env-{suffix}");
        let claims = valid_claims(&suffix, &environment_id, "task.write");
        let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
        let (mut create, request_id, idempotency_key) = create_request(&suffix, &environment_id);
        if wrong_namespace {
            create.namespace = "wrong.namespace".to_owned();
        } else {
            create.version = 2;
        }
        let body = serde_json::to_string(&create).expect("request JSON");
        let before: i64 =
            sqlx::query_scalar("SELECT count(*) FROM tasks WHERE environment_id = $1")
                .bind(&environment_id)
                .fetch_one(&pool)
                .await
                .expect("task count before invalid DTO");
        let response =
            post_create(&session, &token, Some(&request_id), &idempotency_key, &body).await;
        assert!(
            response.starts_with("HTTP/1.1 400 Bad Request"),
            "{response}"
        );
        let after: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks WHERE environment_id = $1")
            .bind(&environment_id)
            .fetch_one(&pool)
            .await
            .expect("task count after invalid DTO");
        assert_eq!(after, before);
    }

    let db = orion_db::OrionDb::new(
        pool.clone(),
        orion_db::SystemClock,
        orion_db::RandomIdGenerator,
    );
    let suffix = unique("retry-dto");
    let environment_id = format!("env-{suffix}");
    let created = db
        .submit_task(orion_db::SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.clone(),
            idempotency_key: format!("idem-{suffix}"),
            targets: vec!["//app:server".to_owned()],
            source: None,
            request_id: format!("req-seed-{suffix}"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("seed task");
    sqlx::query("UPDATE tasks SET status = 'failed' WHERE task_id = $1")
        .bind(&created.task_id)
        .execute(&pool)
        .await
        .expect("fail task");
    sqlx::query("UPDATE build_attempts SET status = 'failed' WHERE attempt_id = $1")
        .bind(&created.attempt_id)
        .execute(&pool)
        .await
        .expect("fail attempt");
    let claims = valid_claims(&suffix, &environment_id, "task.write");
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
    let request_id = format!("req-retry-{suffix}");

    for wrong_namespace in [true, false] {
        let mut request = orion_contracts::RetryRequest::example();
        if wrong_namespace {
            request.namespace = "wrong.namespace".to_owned();
        } else {
            request.version = 2;
        }
        let body = serde_json::to_string(&request).expect("retry JSON");
        let before: i64 =
            sqlx::query_scalar("SELECT count(*) FROM build_attempts WHERE task_id = $1")
                .bind(&created.task_id)
                .fetch_one(&pool)
                .await
                .expect("attempt count before invalid DTO");
        let response =
            post_retry_body(&session, &created.task_id, &token, Some(&request_id), &body).await;
        assert!(
            response.starts_with("HTTP/1.1 400 Bad Request"),
            "{response}"
        );
        let after: i64 =
            sqlx::query_scalar("SELECT count(*) FROM build_attempts WHERE task_id = $1")
                .bind(&created.task_id)
                .fetch_one(&pool)
                .await
                .expect("attempt count after invalid DTO");
        assert_eq!(after, before);
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn retry_invalid_signature_algorithm_issuer_and_audience_do_not_add_attempts() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("migrate pool");
    orion_db::migrate(&pool).await.expect("migrate");

    for prefix in [
        "retry-wrong-signature",
        "retry-wrong-alg",
        "retry-wrong-iss",
        "retry-wrong-aud",
    ] {
        let suffix = unique(prefix);
        let environment_id = format!("env-{suffix}");
        let created = seed_failed_task(&pool, &environment_id, &suffix).await;
        let mut claims = valid_claims(&suffix, &environment_id, "task.write");
        let token = match prefix {
            "retry-wrong-signature" => {
                encode_test_jwt("orion-test-wrong-secret-012345678901234567890", &claims)
                    .expect("wrongly signed jwt")
            }
            "retry-wrong-alg" => jsonwebtoken::encode(
                &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS384),
                &claims,
                &jsonwebtoken::EncodingKey::from_secret(session.jwt_hmac_secret().as_bytes()),
            )
            .expect("HS384 jwt"),
            "retry-wrong-iss" => {
                claims.iss = "https://orion.test/wrong-issuer".to_owned();
                encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt")
            }
            "retry-wrong-aud" => {
                claims.aud = vec!["orion.v1.wrong-audience".to_owned()];
                encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt")
            }
            _ => unreachable!(),
        };
        let request_id = format!("req-retry-{suffix}");
        assert_retry_rejected_without_attempt(
            &session,
            &pool,
            &created.task_id,
            &token,
            Some(&request_id),
            "HTTP/1.1 401 Unauthorized",
        )
        .await;
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn retry_invalid_jwt_time_and_subject_do_not_add_attempts() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("migrate pool");
    orion_db::migrate(&pool).await.expect("migrate");

    for prefix in ["retry-expired", "retry-future-nbf", "retry-colon-sub"] {
        let suffix = unique(prefix);
        let environment_id = format!("env-{suffix}");
        let created = seed_failed_task(&pool, &environment_id, &suffix).await;
        let mut claims = valid_claims(&suffix, &environment_id, "task.write");
        match prefix {
            "retry-expired" => claims.exp = claims.nbf,
            "retry-future-nbf" => {
                claims.nbf += 60;
                claims.exp += 60;
            }
            "retry-colon-sub" => claims.sub = "service:worker01".to_owned(),
            _ => unreachable!(),
        }
        let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
        let request_id = format!("req-retry-{suffix}");
        assert_retry_rejected_without_attempt(
            &session,
            &pool,
            &created.task_id,
            &token,
            Some(&request_id),
            "HTTP/1.1 401 Unauthorized",
        )
        .await;
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn retry_invalid_claim_ids_and_request_id_do_not_add_attempts() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("migrate pool");
    orion_db::migrate(&pool).await.expect("migrate");

    for (prefix, invalid_environment) in [
        ("retry-invalid-environment", true),
        ("retry-invalid-jti", false),
    ] {
        let suffix = unique(prefix);
        let environment_id = format!("env-{suffix}");
        let created = seed_failed_task(&pool, &environment_id, &suffix).await;
        let mut claims = valid_claims(&suffix, &environment_id, "task.write");
        if invalid_environment {
            claims.environment_id = "env:invalid".to_owned();
        } else {
            claims.jti = "jti:invalid".to_owned();
        }
        let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
        let request_id = format!("req-retry-{suffix}");
        assert_retry_rejected_without_attempt(
            &session,
            &pool,
            &created.task_id,
            &token,
            Some(&request_id),
            "HTTP/1.1 401 Unauthorized",
        )
        .await;
    }

    let suffix = unique("retry-invalid-request-id");
    let environment_id = format!("env-{suffix}");
    let created = seed_failed_task(&pool, &environment_id, &suffix).await;
    let claims = valid_claims(&suffix, &environment_id, "task.write");
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
    assert_retry_rejected_without_attempt(
        &session,
        &pool,
        &created.task_id,
        &token,
        Some("bad..request"),
        "HTTP/1.1 400 Bad Request",
    )
    .await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn retry_missing_malformed_and_excessive_ttl_credentials_do_not_add_attempts() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("migrate pool");
    orion_db::migrate(&pool).await.expect("migrate");

    for prefix in [
        "retry-missing-bearer",
        "retry-malformed-bearer",
        "retry-excessive-ttl",
    ] {
        let suffix = unique(prefix);
        let environment_id = format!("env-{suffix}");
        let created = seed_failed_task(&pool, &environment_id, &suffix).await;
        let request_id = format!("req-retry-{suffix}");
        match prefix {
            "retry-missing-bearer" => {
                let body = serde_json::to_string(&orion_contracts::RetryRequest::example())
                    .expect("retry JSON");
                let headers = format!(
                    "content-type: application/json\r\ncontent-length: {}\r\nx-request-id: {}\r\n",
                    body.len(),
                    request_id
                );
                let path = format!("/v1/tasks/{}/retry", created.task_id);
                let (address, server) = spawn_app(app_state().await).await;
                let response = request(address, "POST", &path, &headers, &body).await;
                server.abort();
                assert!(
                    response.starts_with("HTTP/1.1 401 Unauthorized"),
                    "{response}"
                );
                let count: i64 =
                    sqlx::query_scalar("SELECT count(*) FROM build_attempts WHERE task_id = $1")
                        .bind(&created.task_id)
                        .fetch_one(&pool)
                        .await
                        .expect("attempt count after missing bearer");
                assert_eq!(count, 1);
            }
            "retry-malformed-bearer" => {
                assert_retry_rejected_without_attempt(
                    &session,
                    &pool,
                    &created.task_id,
                    "not-a-compact-jws",
                    Some(&request_id),
                    "HTTP/1.1 401 Unauthorized",
                )
                .await;
            }
            "retry-excessive-ttl" => {
                let mut claims = valid_claims(&suffix, &environment_id, "task.write");
                claims.exp = claims.nbf + 901;
                let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
                assert_retry_rejected_without_attempt(
                    &session,
                    &pool,
                    &created.task_id,
                    &token,
                    Some(&request_id),
                    "HTTP/1.1 401 Unauthorized",
                )
                .await;
            }
            _ => unreachable!(),
        }
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn retry_missing_cross_environment_and_cap_rejections_do_not_add_attempts() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("migrate pool");
    orion_db::migrate(&pool).await.expect("migrate");

    let suffix = unique("retry-missing");
    let environment_id = format!("env-{suffix}");
    let claims = valid_claims(&suffix, &environment_id, "task.write");
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
    let request_id = format!("req-retry-{suffix}");
    let missing_task_id = unique("task-missing-");
    assert_retry_rejected_without_attempt(
        &session,
        &pool,
        &missing_task_id,
        &token,
        Some(&request_id),
        "HTTP/1.1 404 Not Found",
    )
    .await;

    let suffix = unique("retry-cross-environment");
    let environment_id = format!("env-{suffix}");
    let other_environment_id = format!("env-other-{suffix}");
    let created = seed_failed_task(&pool, &environment_id, &suffix).await;
    let claims = valid_claims(&suffix, &other_environment_id, "task.write");
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
    let request_id = format!("req-retry-{suffix}");
    assert_retry_rejected_without_attempt(
        &session,
        &pool,
        &created.task_id,
        &token,
        Some(&request_id),
        "HTTP/1.1 404 Not Found",
    )
    .await;

    let suffix = unique("retry-cap");
    let environment_id = format!("env-{suffix}");
    let created = seed_failed_task(&pool, &environment_id, &suffix).await;
    fill_pending_cap(&pool, &environment_id, &suffix).await;
    let claims = valid_claims(&suffix, &environment_id, "task.write");
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
    let request_id = format!("req-retry-{suffix}");
    assert_retry_rejected_without_attempt(
        &session,
        &pool,
        &created.task_id,
        &token,
        Some(&request_id),
        "HTTP/1.1 503 Service Unavailable",
    )
    .await;
}
