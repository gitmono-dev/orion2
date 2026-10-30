use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use orion_db::{OrionDb, RandomIdGenerator, RegisterSession, SystemClock};
use orion_server::AppState;
use orion_test_support::InfraSession;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn unique(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    format!("{prefix}-{nanos}")
}

async fn health(address: SocketAddr) -> std::io::Result<String> {
    let mut stream = tokio::net::TcpStream::connect(address).await?;
    stream
        .write_all(b"GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .await?;
    let mut response = String::new();
    stream.read_to_string(&mut response).await?;
    Ok(response)
}

async fn wait_healthy(address: SocketAddr) {
    for _ in 0..100 {
        if let Ok(Ok(response)) =
            tokio::time::timeout(Duration::from_millis(250), health(address)).await
        {
            assert!(response.starts_with("HTTP/1.1 200"), "{response}");
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("server did not become healthy");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn second_app_state_conflicts_without_fencing_or_replacing_listener() {
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pool");
    orion_db::migrate(&pool).await.expect("migrate");
    let db = OrionDb::new(pool, SystemClock, RandomIdGenerator);
    let state = AppState::connect(&url, session.jwt_hmac_secret())
        .await
        .expect("app state");
    let first_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("first listener");
    let first_address = first_listener.local_addr().expect("first address");
    let first = tokio::spawn(serve(first_listener, state.clone()));
    wait_healthy(first_address).await;
    let environment_id = unique("env-app-state");
    let session_id = db
        .register_session(RegisterSession {
            environment_id,
            worker_id: "worker01".to_owned(),
            hostname: "worker-host01".to_owned(),
            credential_id: unique("cred-app-state"),
            request_id: unique("req-app-state"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("connected session");
    let second_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("second listener");
    let second_address = second_listener.local_addr().expect("second address");
    let err = tokio::time::timeout(
        Duration::from_secs(1),
        serve(second_listener, state.clone()),
    )
    .await
    .expect("second AppState did not conflict")
    .expect_err("second AppState unexpectedly listened");
    assert!(err.to_string().contains("conflict"), "{err}");
    assert!(
        tokio::net::TcpStream::connect(second_address)
            .await
            .is_err(),
        "second AppState left a listener behind"
    );
    let status: String =
        sqlx::query_scalar("SELECT status FROM worker_sessions WHERE session_id = $1")
            .bind(&session_id)
            .fetch_one(db.pool())
            .await
            .expect("session status");
    assert_eq!(status, "connected");
    let response = health(first_address).await.expect("first server health");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(!first.is_finished());
    first.abort();
}

async fn serve(listener: tokio::net::TcpListener, state: AppState) -> std::io::Result<()> {
    orion_server::serve(listener, state).await
}
