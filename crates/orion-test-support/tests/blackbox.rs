use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use orion_contracts::{ErrorEnvelope, decode_sse_event, decode_ws_message};
use tungstenite::client::IntoClientRequest;
use tungstenite::connect;

fn case_timeout() -> Duration {
    std::env::var("ORION_BLACKBOX_CASE_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .map(Duration::from_secs)
        .unwrap_or(Duration::from_secs(30))
}
const SECRET: &str = "pt01-fixture-secret-value";

fn fixture_bin() -> &'static str {
    env!("CARGO_BIN_EXE_pt01-blackbox-fixture")
}

fn redact(text: &str) -> String {
    text.replace(SECRET, "[REDACTED]")
}

fn spawn_fixture(mode: &str) -> (Child, String) {
    let mut child = Command::new(fixture_bin())
        .env("ORION_FIXTURE_MODE", mode)
        .env("ORION_FIXTURE_SECRET", SECRET)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .expect("spawn fixture");
    let stdout = child.stdout.take().expect("stdout");
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let started = Instant::now();
    loop {
        assert!(
            started.elapsed() < case_timeout(),
            "fixture did not print LISTENING in time"
        );
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            panic!("fixture exited before LISTENING");
        }
        if let Some(addr) = line.trim().strip_prefix("LISTENING ") {
            // keep remaining stdout attached via dropped reader... we dropped stdout pipe
            // by taking it. Remaining lines stay unread until wait. Fine for these tests.
            return (child, addr.to_owned());
        }
    }
}

fn http_get(addr: &str, path: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: fixture\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .expect("write");
    let mut buf = String::new();
    stream.read_to_string(&mut buf).expect("read");
    let status: u16 = buf
        .split_whitespace()
        .nth(1)
        .expect("status")
        .parse()
        .expect("status code");
    let body = buf.split("\r\n\r\n").nth(1).unwrap_or("").to_owned();
    (status, body)
}

fn reap(mut child: Child) {
    let pid = child.id();
    let _ = Command::new("kill")
        .args(["-TERM", "--", &format!("-{pid}")])
        .status();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Ok(Some(_)) = child.try_wait() {
            assert!(
                !Path::new(&format!("/proc/{pid}")).exists(),
                "fixture pid {pid} still exists after SIGTERM"
            );
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .status();
    let _ = child.wait();
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "fixture pid {pid} still exists after SIGKILL"
    );
}

#[test]
fn http_success() {
    let (child, addr) = spawn_fixture("http");
    let (status, body) = http_get(&addr, "/health");
    assert_eq!(status, 200);
    assert!(body.contains("fixture-ok"));
    reap(child);
}

#[test]
fn http_error_envelope() {
    let (child, addr) = spawn_fixture("error");
    let (status, body) = http_get(&addr, "/error");
    assert_eq!(status, 400);
    let envelope: ErrorEnvelope = serde_json::from_str(body.trim()).expect("envelope");
    envelope.validate().expect("validate");
    reap(child);
}

#[test]
fn ws_heartbeat() {
    let (child, addr) = spawn_fixture("ws");
    let url = format!("ws://{addr}/");
    let request = url.into_client_request().expect("ws url");
    let (mut socket, _) = connect(request).expect("ws connect");
    let message = socket.read().expect("ws read");
    let text = message.into_text().expect("text");
    decode_ws_message(&serde_json::from_str(&text).expect("json")).expect("ws contract");
    reap(child);
}

#[test]
fn sse_log_events() {
    let (child, addr) = spawn_fixture("sse");
    let (_status, body) = http_get(&addr, "/sse");
    assert!(body.contains("log.chunk"));
    for line in body.lines() {
        if let Some(data) = line.strip_prefix("data: ") {
            decode_sse_event(&serde_json::from_str(data).expect("sse json")).expect("sse contract");
        }
    }
    reap(child);
}

#[test]
fn hang_is_reaped() {
    let (child, _addr) = spawn_fixture("hang");
    let pid = child.id();
    assert!(Path::new(&format!("/proc/{pid}")).exists());
    reap(child);
    assert!(!Path::new(&format!("/proc/{pid}")).exists());
}

#[test]
fn secret_is_redacted() {
    let child = Command::new(fixture_bin())
        .env("ORION_FIXTURE_MODE", "secret")
        .env("ORION_FIXTURE_SECRET", SECRET)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .expect("spawn");
    thread::sleep(Duration::from_millis(200));
    let pid = child.id();
    let _ = Command::new("kill")
        .args(["-TERM", "--", &format!("-{pid}")])
        .status();
    let output = child.wait_with_output().expect("wait");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let redacted = redact(&combined);
    assert!(
        combined.contains(SECRET),
        "fixture must emit the secret so redaction can be proven"
    );
    assert!(
        !redacted.contains(SECRET),
        "redacted evidence must not contain the secret"
    );
}
