use std::io::{BufRead, BufReader, Read, Write};
use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use orion_contracts::{
    JwtClaims, SERVER_HTTP_JWT_POLICY, TargetStatusItem, TargetStatusListResponse,
};
use orion_db::{
    Clock, OrionDb, RandomIdGenerator, RegisterSession, SubmitTask, SystemClock,
    TargetStatusListQuery, UpsertTargetStatus,
};
use orion_server::AppState;
use orion_test_support::{InfraSession, encode_test_jwt};

static TEST_LOCK: futures_util::lock::Mutex<()> = futures_util::lock::Mutex::new(());

struct Fixture {
    session: InfraSession,
    address: SocketAddr,
    server: tokio::task::JoinHandle<()>,
    environment_id: String,
    attempt_id: String,
    other_attempt_id: String,
    expected: Vec<TargetStatusItem>,
}

fn unique(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    format!("{prefix}-{nanos}")
}

async fn fixture() -> Fixture {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pool");
    orion_db::migrate(&pool).await.expect("migrate");
    let db = OrionDb::new(pool, SystemClock, RandomIdGenerator);
    let environment_id = unique("env-targets");
    let seeded = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: environment_id.clone(),
            idempotency_key: unique("idem-targets"),
            targets: vec!["//app:one".to_owned(), "//app:two".to_owned()],
            source: None,
            request_id: unique("req-targets"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("submit");
    db.register_session(RegisterSession {
        environment_id: environment_id.clone(),
        worker_id: "worker01".to_owned(),
        hostname: "worker-host01".to_owned(),
        credential_id: unique("cred-targets"),
        request_id: unique("req-register"),
        actor: "service01".to_owned(),
    })
    .await
    .expect("register");
    let now = SystemClock.now();
    let claim = db
        .claim_next_pending_attempt(&environment_id, "worker01", now)
        .await
        .expect("claim")
        .expect("pending attempt");
    assert_eq!(claim.attempt_id, seeded.attempt_id);
    for path in ["//app:one", "//app:two"] {
        let name = path.split(':').next_back().expect("target name");
        db.upsert_target_status(UpsertTargetStatus {
            environment_id: environment_id.clone(),
            attempt_id: claim.attempt_id.clone(),
            lease_id: claim.lease_id.clone(),
            worker_id: "worker01".to_owned(),
            target_path: path.to_owned(),
            target_package: "//app".to_owned(),
            target_name: name.to_owned(),
            target_configuration: "linux-x86_64".to_owned(),
            category: "compile".to_owned(),
            identifier: format!("app:{name}"),
            action: "build".to_owned(),
            status: "running".to_owned(),
        })
        .await
        .expect("upsert status");
    }
    let rows = db
        .list_target_statuses(
            &environment_id,
            &claim.attempt_id,
            TargetStatusListQuery {
                limit: Some(100),
                cursor: None,
            },
        )
        .await
        .expect("status rows");
    let mut expected = rows
        .items
        .into_iter()
        .map(|row| TargetStatusItem {
            namespace: "orion.v1".to_owned(),
            version: 1,
            status_id: row.status_id,
            attempt_id: row.attempt_id,
            task_id: row.task_id,
            target_path: row.target_path,
            target_package: row.target_package,
            target_name: row.target_name,
            target_configuration: row.target_configuration,
            category: row.category,
            identifier: row.identifier,
            action: row.action,
            status: row.status,
            created_at: row.created_at.to_rfc3339(),
            updated_at: row.updated_at.to_rfc3339(),
        })
        .collect::<Vec<_>>();
    expected.sort_by(|left, right| left.status_id.cmp(&right.status_id));
    assert_eq!(expected.len(), 2);
    let other_attempt_id = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: unique("env-other"),
            idempotency_key: unique("idem-other"),
            targets: vec!["//app:other".to_owned()],
            source: None,
            request_id: unique("req-other"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("other environment")
        .attempt_id;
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
    Fixture {
        session,
        address,
        server,
        environment_id,
        attempt_id: claim.attempt_id,
        other_attempt_id,
        expected,
    }
}

fn token(fixture: &Fixture, scope: &str) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_secs() as i64;
    let claims = JwtClaims {
        iss: SERVER_HTTP_JWT_POLICY.iss.to_owned(),
        aud: vec![SERVER_HTTP_JWT_POLICY.aud.to_owned()],
        sub: "service01".to_owned(),
        environment_id: fixture.environment_id.clone(),
        scope: scope.to_owned(),
        exp: now + 60,
        nbf: now,
        jti: unique("jti-targets"),
    };
    encode_test_jwt(fixture.session.jwt_hmac_secret(), &claims).expect("service jwt")
}

async fn get_targets(
    address: SocketAddr,
    attempt_id: &str,
    query: &str,
    token: String,
    request_id: Option<&str>,
) -> (u16, String) {
    let attempt_id = attempt_id.to_owned();
    let query = query.to_owned();
    let request_id = request_id
        .map(|value| format!("x-request-id: {value}\r\n"))
        .unwrap_or_default();
    tokio::task::spawn_blocking(move || {
        let path = if query.is_empty() {
            format!("/v1/attempts/{attempt_id}/targets")
        } else {
            format!("/v1/attempts/{attempt_id}/targets?{query}")
        };
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nauthorization: Bearer {token}\r\n{request_id}\r\n"
        );
        let mut stream = std::net::TcpStream::connect(address).expect("HTTP connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("read timeout");
        stream.write_all(request.as_bytes()).expect("HTTP write");
        let mut reader = BufReader::new(stream);
        let mut status = None;
        loop {
            let mut line = String::new();
            let count = reader.read_line(&mut line).expect("HTTP headers");
            assert!(count > 0, "missing HTTP headers");
            if status.is_none() {
                status = line
                    .split_whitespace()
                    .nth(1)
                    .and_then(|value| value.parse::<u16>().ok());
            }
            if line.trim().is_empty() {
                break;
            }
        }
        let mut body = String::new();
        reader.read_to_string(&mut body).expect("HTTP body");
        (status.expect("HTTP status"), body)
    })
    .await
    .expect("HTTP client")
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn targets_read_all_pages_without_duplicates() {
    let _guard = TEST_LOCK.lock().await;
    let fixture = fixture().await;
    let (status, body) = get_targets(
        fixture.address,
        &fixture.attempt_id,
        "limit=1",
        token(&fixture, "task.read"),
        Some("req-targets-http"),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let first: TargetStatusListResponse = serde_json::from_str(&body).expect("first page");
    first.validate().expect("valid first page");
    assert_eq!(first.items.len(), 1);
    assert_eq!(first.items[0].attempt_id, fixture.attempt_id);
    assert_eq!(first.items[0].status, "running");
    let cursor = first.next_cursor.clone().expect("next cursor");
    let (status, body) = get_targets(
        fixture.address,
        &fixture.attempt_id,
        &format!("limit=1&cursor={cursor}"),
        token(&fixture, "task.read"),
        Some("req-targets-http"),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let second: TargetStatusListResponse = serde_json::from_str(&body).expect("second page");
    second.validate().expect("valid second page");
    assert_eq!(second.items.len(), 1);
    assert!(second.next_cursor.is_none());
    assert_ne!(first.items[0].status_id, second.items[0].status_id);
    let mut actual = first
        .items
        .into_iter()
        .chain(second.items)
        .collect::<Vec<_>>();
    actual.sort_by(|left, right| left.status_id.cmp(&right.status_id));
    assert_eq!(actual, fixture.expected);
    fixture.server.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn targets_reject_wrong_scope_missing_request_id_and_other_environment() {
    let _guard = TEST_LOCK.lock().await;
    let fixture = fixture().await;
    let (status, body) = get_targets(
        fixture.address,
        &fixture.attempt_id,
        "",
        token(&fixture, "log.read"),
        Some("req-targets-http"),
    )
    .await;
    assert_eq!(status, 401, "{body}");
    let (status, body) = get_targets(
        fixture.address,
        &fixture.attempt_id,
        "",
        token(&fixture, "task.read"),
        None,
    )
    .await;
    assert_eq!(status, 400, "{body}");
    let (status, body) = get_targets(
        fixture.address,
        &fixture.other_attempt_id,
        "",
        token(&fixture, "task.read"),
        Some("req-targets-http"),
    )
    .await;
    assert_eq!(status, 404, "{body}");
    fixture.server.abort();
}
