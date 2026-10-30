use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use orion_contracts::{JwtClaims, SERVER_RUNNER_JWT_POLICY, WsMessage};
use orion_server::AppState;
use orion_test_support::{InfraSession, encode_test_jwt};
use sqlx::PgPool;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode};
use tokio_tungstenite::tungstenite::{Error, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type Client = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

static TEST_LOCK: futures_util::lock::Mutex<()> = futures_util::lock::Mutex::new(());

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

async fn spawn_app() -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let address = listener.local_addr().expect("local address");
    let state = app_state().await;
    let server = tokio::spawn(async move {
        orion_server::serve(listener, state)
            .await
            .expect("serve app");
    });
    (address, server)
}

async fn pool() -> PgPool {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pool");
    orion_db::migrate(&pool).await.expect("migrate");
    pool
}

fn claims(suffix: &str, worker_id: &str, environment_id: &str, scope: &str) -> JwtClaims {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_secs() as i64;
    JwtClaims {
        iss: SERVER_RUNNER_JWT_POLICY.iss.to_owned(),
        aud: vec![SERVER_RUNNER_JWT_POLICY.aud.to_owned()],
        sub: worker_id.to_owned(),
        environment_id: environment_id.to_owned(),
        scope: scope.to_owned(),
        exp: now + 60,
        nbf: now,
        jti: format!("jti-{suffix}"),
    }
}

fn unique(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    format!("{prefix}{nanos}")
}

async fn connect(address: SocketAddr, token: &str, request_id: &str) -> Result<Client, Error> {
    connect_optional(address, Some(token), Some(request_id)).await
}

async fn connect_optional(
    address: SocketAddr,
    token: Option<&str>,
    request_id: Option<&str>,
) -> Result<Client, Error> {
    let mut request = format!("ws://{address}/v1/workers")
        .into_client_request()
        .expect("client request");
    if let Some(token) = token {
        request.headers_mut().insert(
            "authorization",
            HeaderValue::from_str(&format!("Bearer {token}")).expect("authorization header"),
        );
    }
    if let Some(request_id) = request_id {
        request.headers_mut().insert(
            "x-request-id",
            HeaderValue::from_str(request_id).expect("request id header"),
        );
    }
    tokio_tungstenite::connect_async(request)
        .await
        .map(|(socket, _)| socket)
}

async fn register(socket: &mut Client, worker_id: &str, environment_id: &str) {
    let register = WsMessage::Register {
        namespace: "orion.v1".to_owned(),
        version: 1,
        worker_id: worker_id.to_owned(),
        hostname: "worker-host01".to_owned(),
        environment_id: environment_id.to_owned(),
    };
    let text = serde_json::to_string(&register).expect("register JSON");
    socket
        .send(Message::Text(text.into()))
        .await
        .expect("send register");
}

async fn connected_count(pool: &PgPool, environment_id: &str, worker_id: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM worker_sessions
         WHERE environment_id = $1 AND worker_id = $2 AND status = 'connected'",
    )
    .bind(environment_id)
    .bind(worker_id)
    .fetch_one(pool)
    .await
    .expect("connected session count")
}

async fn wait_connected(pool: &PgPool, environment_id: &str, worker_id: &str) {
    for _ in 0..40 {
        if connected_count(pool, environment_id, worker_id).await == 1 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("worker did not register");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn upgrade_rejects_non_runner_scope() {
    let _guard = TEST_LOCK.lock().await;
    let suffix = unique("scope");
    let environment_id = format!("env-{suffix}");
    let session = InfraSession::from_env().expect("test infra");
    let claims = claims(&suffix, "worker01", &environment_id, "task.write");
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
    let (address, server) = spawn_app().await;
    let error = connect(address, &token, "req-scope01")
        .await
        .expect_err("upgrade must fail");
    server.abort();
    match error {
        Error::Http(response) => assert_eq!(response.status(), StatusCode::UNAUTHORIZED),
        other => panic!("unexpected connection error: {other}"),
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn register_rejects_worker_and_environment_mismatch() {
    let _guard = TEST_LOCK.lock().await;
    let pool = pool().await;
    let session = InfraSession::from_env().expect("test infra");
    for wrong_worker in [true, false] {
        let suffix = unique(if wrong_worker {
            "worker"
        } else {
            "environment"
        });
        let environment_id = format!("env-{suffix}");
        let other_environment_id = format!("env-other-{suffix}");
        let claims = claims(&suffix, "worker01", &environment_id, "runner.connect");
        let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
        let (address, server) = spawn_app().await;
        let mut socket = connect(address, &token, "req-register01")
            .await
            .expect("upgrade");
        let worker_id = if wrong_worker { "worker02" } else { "worker01" };
        let register_environment = if wrong_worker {
            &environment_id
        } else {
            &other_environment_id
        };
        register(&mut socket, worker_id, register_environment).await;
        let _ = tokio::time::timeout(Duration::from_secs(2), socket.next()).await;
        server.abort();
        assert_eq!(
            connected_count(&pool, register_environment, worker_id).await,
            0
        );
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn register_rejects_second_session_and_audits_request_and_credential() {
    let _guard = TEST_LOCK.lock().await;
    let pool = pool().await;
    let session = InfraSession::from_env().expect("test infra");
    let suffix = unique("duplicate");
    let environment_id = format!("env-{suffix}");
    let claims = claims(&suffix, "worker01", &environment_id, "runner.connect");
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
    let (address, server) = spawn_app().await;
    let mut first = connect(address, &token, "req-first01")
        .await
        .expect("first upgrade");
    register(&mut first, "worker01", &environment_id).await;
    wait_connected(&pool, &environment_id, "worker01").await;

    let mut second = connect(address, &token, "req-second01")
        .await
        .expect("second upgrade");
    register(&mut second, "worker01", &environment_id).await;
    let _ = tokio::time::timeout(Duration::from_secs(2), second.next()).await;
    assert_eq!(connected_count(&pool, &environment_id, "worker01").await, 1);
    let (request_id, session_id): (String, String) = sqlx::query_as(
        "SELECT request_id, resource_id FROM audit_events
         WHERE action = 'worker.register' AND environment_id = $1",
    )
    .bind(&environment_id)
    .fetch_one(&pool)
    .await
    .expect("register audit");
    orion_contracts::ids::validate_id("request_id", &request_id).expect("valid request id");
    assert_ne!(request_id, session_id);
    let credential_id: String =
        sqlx::query_scalar("SELECT credential_id FROM worker_sessions WHERE session_id = $1")
            .bind(&session_id)
            .fetch_one(&pool)
            .await
            .expect("credential id");
    assert_eq!(credential_id, "worker01");
    server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn serve_disconnects_stale_sessions_before_accepting_connections() {
    let _guard = TEST_LOCK.lock().await;
    let pool = pool().await;
    let session = InfraSession::from_env().expect("test infra");
    let suffix = unique("startup-fence");
    let environment_id = format!("env-{suffix}");
    let claims = claims(&suffix, "worker01", &environment_id, "runner.connect");
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
    let (address, server) = spawn_app().await;
    let mut socket = connect(address, &token, "req-startup-fence")
        .await
        .expect("upgrade");
    register(&mut socket, "worker01", &environment_id).await;
    wait_connected(&pool, &environment_id, "worker01").await;
    server.abort();
    drop(socket);

    let (_address, server) = spawn_app().await;
    for _ in 0..40 {
        if connected_count(&pool, &environment_id, "worker01").await == 0 {
            server.abort();
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    server.abort();
    panic!("serve accepted connections without fencing stale sessions");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn register_timeout_does_not_insert_connected_session() {
    let _guard = TEST_LOCK.lock().await;
    let pool = pool().await;
    let session = InfraSession::from_env().expect("test infra");
    let suffix = unique("timeout");
    let environment_id = format!("env-{suffix}");
    let claims = claims(&suffix, "worker01", &environment_id, "runner.connect");
    let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
    let (address, server) = spawn_app().await;
    let mut socket = connect(address, &token, "req-timeout01")
        .await
        .expect("upgrade");
    let _ = tokio::time::timeout(Duration::from_secs(7), socket.next())
        .await
        .expect("server must close after the five-second deadline");
    server.abort();
    assert_eq!(connected_count(&pool, &environment_id, "worker01").await, 0);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn upgrade_rejects_missing_malformed_and_invalid_credentials_and_header() {
    let _guard = TEST_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra");
    let suffix = unique("upgrade-rejections");
    let environment_id = format!("env-{suffix}");
    let claims = claims(&suffix, "worker01", &environment_id, "runner.connect");
    let wrong_signature = encode_test_jwt("orion-test-wrong-secret-012345678901234567890", &claims)
        .expect("wrongly signed jwt");
    let wrong_algorithm = jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS384),
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(session.jwt_hmac_secret().as_bytes()),
    )
    .expect("HS384 jwt");
    let valid = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
    let cases = [
        (None, Some("req-missing-bearer"), StatusCode::UNAUTHORIZED),
        (
            Some("not-a-compact-jws"),
            Some("req-malformed-bearer"),
            StatusCode::UNAUTHORIZED,
        ),
        (
            Some(wrong_signature.as_str()),
            Some("req-wrong-signature"),
            StatusCode::UNAUTHORIZED,
        ),
        (
            Some(wrong_algorithm.as_str()),
            Some("req-wrong-algorithm"),
            StatusCode::UNAUTHORIZED,
        ),
        (Some(valid.as_str()), None, StatusCode::BAD_REQUEST),
    ];

    for (token, request_id, expected_status) in cases {
        let (address, server) = spawn_app().await;
        let error = connect_optional(address, token, request_id)
            .await
            .expect_err("upgrade must fail");
        server.abort();
        match error {
            Error::Http(response) => assert_eq!(response.status(), expected_status),
            other => panic!("unexpected connection error: {other}"),
        }
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn upgrade_rejects_invalid_claims_and_request_id() {
    let _guard = TEST_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra");
    for prefix in [
        "wrong-iss",
        "wrong-aud",
        "expired",
        "excessive-ttl",
        "invalid-request-id",
        "invalid-environment",
        "invalid-jti",
        "future-nbf",
    ] {
        let suffix = unique(prefix);
        let environment_id = format!("env-{suffix}");
        let mut claims = claims(&suffix, "worker01", &environment_id, "runner.connect");
        match prefix {
            "wrong-iss" => claims.iss = "https://orion.test/wrong-issuer".to_owned(),
            "wrong-aud" => claims.aud = vec!["orion.v1.wrong-audience".to_owned()],
            "expired" => claims.exp = claims.nbf,
            "excessive-ttl" => claims.exp = claims.nbf + 901,
            "invalid-environment" => claims.environment_id = "env:invalid".to_owned(),
            "invalid-jti" => claims.jti = "jti:invalid".to_owned(),
            "future-nbf" => {
                claims.nbf += 60;
                claims.exp += 60;
            }
            _ => {}
        }
        let token = encode_test_jwt(session.jwt_hmac_secret(), &claims).expect("jwt");
        let request_id = if prefix == "invalid-request-id" {
            "bad..request"
        } else {
            "req-valid01"
        };
        let expected_status = if prefix == "invalid-request-id" {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::UNAUTHORIZED
        };
        let (address, server) = spawn_app().await;
        let error = connect_optional(address, Some(&token), Some(request_id))
            .await
            .expect_err("upgrade must fail");
        server.abort();
        match error {
            Error::Http(response) => assert_eq!(response.status(), expected_status),
            other => panic!("unexpected connection error: {other}"),
        }
    }
}
