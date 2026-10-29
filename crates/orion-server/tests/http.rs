use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use orion_contracts::HealthResponse;

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn health_is_public_and_returns_orion_v1_ok() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let address = listener.local_addr().expect("local address");
    let server = tokio::spawn(async move {
        axum::serve(listener, orion_server::router())
            .await
            .expect("serve health");
    });
    let response = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || {
            let mut stream = TcpStream::connect(address).expect("connect health");
            stream
                .write_all(
                    b"GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
                )
                .expect("write request");
            let mut response = String::new();
            stream.read_to_string(&mut response).expect("read response");
            response
        }),
    )
    .await
    .expect("health timeout")
    .expect("join client");
    server.abort();

    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    let body = response.split_once("\r\n\r\n").expect("HTTP body").1;
    let health: HealthResponse = serde_json::from_str(body).expect("health JSON");
    health.validate().expect("valid health response");
    assert_eq!(health.status, "ok");
    assert_eq!(health.namespace, "orion.v1");
    assert_eq!(health.version, 1);
}
