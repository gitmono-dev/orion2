//! Test-only fixture process. Not an Orion server and not production evidence.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;
use std::time::Duration;

use orion_contracts::{
    ErrorEnvelope, ORION_V1_NAMESPACE, ORION_V1_SCHEMA_VERSION, SseEvent, WsMessage,
};
use tungstenite::accept;

fn main() {
    let mode = std::env::var("ORION_FIXTURE_MODE").unwrap_or_else(|_| "http".to_owned());
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    println!("LISTENING {addr}");
    let _ = std::io::stdout().flush();
    match mode.as_str() {
        "hang" => loop {
            thread::sleep(Duration::from_secs(60));
        },
        "secret" => {
            let secret = std::env::var("ORION_FIXTURE_SECRET").unwrap_or_default();
            eprintln!("fixture-secret-line {secret}");
            serve_http(listener, "health");
        }
        "ws" => serve_ws(listener),
        "sse" => serve_http(listener, "sse"),
        "error" => serve_http(listener, "error"),
        _ => serve_http(listener, "health"),
    }
}

fn serve_http(listener: TcpListener, kind: &str) {
    let (mut stream, _) = listener.accept().expect("accept");
    let mut buf = [0_u8; 1024];
    let _ = stream.read(&mut buf);
    match kind {
        "error" => {
            let body = serde_json::to_vec(&ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "fixture rejected the request",
            ))
            .expect("envelope");
            write_http(&mut stream, 400, "application/json", &body);
        }
        "sse" => {
            let chunk = serde_json::to_string(&SseEvent::LogChunk {
                namespace: ORION_V1_NAMESPACE.to_owned(),
                version: ORION_V1_SCHEMA_VERSION,
                environment_id: "env01".to_owned(),
                attempt_id: "att01".to_owned(),
                sequence: 1,
                cursor: "1".to_owned(),
                data: "hello".to_owned(),
            })
            .expect("chunk");
            let complete = serde_json::to_string(&SseEvent::LogComplete {
                namespace: ORION_V1_NAMESPACE.to_owned(),
                version: ORION_V1_SCHEMA_VERSION,
                environment_id: "env01".to_owned(),
                attempt_id: "att01".to_owned(),
                sequence: 2,
                cursor: "2".to_owned(),
            })
            .expect("complete");
            let body = format!("data: {chunk}\n\ndata: {complete}\n\n");
            write_http(&mut stream, 200, "text/event-stream", body.as_bytes());
        }
        _ => write_http(&mut stream, 200, "text/plain", b"fixture-ok\n"),
    }
}

fn serve_ws(listener: TcpListener) {
    let (stream, _) = listener.accept().expect("accept");
    let mut socket = accept(stream).expect("ws handshake");
    let heartbeat = WsMessage::Heartbeat {
        namespace: ORION_V1_NAMESPACE.to_owned(),
        version: ORION_V1_SCHEMA_VERSION,
        worker_id: "worker01".to_owned(),
    };
    let payload = serde_json::to_string(&heartbeat).expect("ws json");
    socket
        .send(tungstenite::Message::Text(payload.into()))
        .expect("ws send");
    let _ = socket.close(None);
}

fn write_http(stream: &mut std::net::TcpStream, status: u16, content_type: &str, body: &[u8]) {
    let reason = if status == 200 { "OK" } else { "Bad Request" };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nServer: pt01-blackbox-fixture\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).expect("write header");
    stream.write_all(body).expect("write body");
}
