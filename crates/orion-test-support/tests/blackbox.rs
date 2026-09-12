use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use orion_contracts::{ErrorEnvelope, decode_sse_event, decode_ws_message};
use tungstenite::client::IntoClientRequest;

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

fn remaining(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

fn assert_within_deadline(deadline: Instant, what: &str) {
    assert!(
        Instant::now() < deadline,
        "{what}: exceeded {secs}s case bound",
        secs = case_timeout().as_secs()
    );
}

struct Fixture {
    child: Option<Child>,
    pid: u32,
    addr: String,
    deadline: Instant,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            reap(child);
        }
    }
}

impl Fixture {
    fn spawn(mode: &str) -> Self {
        let deadline = Instant::now() + case_timeout();
        let mut child = Command::new(fixture_bin())
            .env("ORION_FIXTURE_MODE", mode)
            .env("ORION_FIXTURE_SECRET", SECRET)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .expect("spawn fixture");
        let pid = child.id();
        assert!(pid > 1, "fixture pid must be a real subprocess");
        let stdout = child.stdout.take().expect("stdout");
        let mut fixture = Self {
            child: Some(child),
            pid,
            addr: String::new(),
            deadline,
        };
        fixture.addr = wait_for_listening(stdout, deadline);
        fixture
    }

    fn take_child(&mut self) -> Child {
        self.child.take().expect("fixture child")
    }
}

fn expect_clean_exit(fixture: &mut Fixture) {
    let pid = fixture.pid;
    let deadline = fixture.deadline;
    let mut child = fixture.take_child();
    match wait_exit(&mut child, deadline) {
        Some(status) => {
            inspect_status(status, pid);
            assert!(
                status.success(),
                "fixture pid {pid} must exit 0 after serving, got {status:?}"
            );
            assert_no_residual(pid);
        }
        None => {
            let _ = reap(child);
            panic!("fixture pid {pid} did not exit after serving");
        }
    }
}

fn wait_for_listening(stdout: impl Read + Send + 'static, deadline: Instant) -> String {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => {
                    let _ = tx.send(Err("fixture exited before LISTENING".to_owned()));
                    return;
                }
                Ok(_) => {
                    if let Some(addr) = line.trim().strip_prefix("LISTENING ") {
                        let _ = tx.send(Ok(addr.to_owned()));
                        return;
                    }
                }
                Err(err) => {
                    let _ = tx.send(Err(format!("fixture stdout: {err}")));
                    return;
                }
            }
        }
    });
    let wait = remaining(deadline).max(Duration::from_millis(1));
    match rx.recv_timeout(wait) {
        Ok(Ok(addr)) => addr,
        Ok(Err(message)) => panic!("{message}"),
        Err(_) => panic!("fixture did not print LISTENING in time"),
    }
}

fn connect_deadline(addr: &str, deadline: Instant) -> TcpStream {
    assert_within_deadline(deadline, "connect");
    let timeout = remaining(deadline).max(Duration::from_millis(1));
    let parsed: SocketAddr = addr.parse().expect("fixture addr");
    let stream = TcpStream::connect_timeout(&parsed, timeout).expect("connect");
    let io_timeout = remaining(deadline).max(Duration::from_millis(1));
    stream
        .set_read_timeout(Some(io_timeout))
        .expect("read timeout");
    stream
        .set_write_timeout(Some(io_timeout))
        .expect("write timeout");
    stream
}

fn http_get(addr: &str, path: &str, deadline: Instant) -> (u16, String) {
    let mut stream = connect_deadline(addr, deadline);
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: fixture\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .expect("write");
    let mut buf = String::new();
    stream.read_to_string(&mut buf).expect("read");
    assert_within_deadline(deadline, "http read");
    let status: u16 = buf
        .split_whitespace()
        .nth(1)
        .expect("status")
        .parse()
        .expect("status code");
    let body = buf.split("\r\n\r\n").nth(1).unwrap_or("").to_owned();
    (status, body)
}

fn pgroup_members(pgid: u32) -> Vec<u32> {
    let output = Command::new("pgrep")
        .args(["-g", &pgid.to_string()])
        .output()
        .expect("pgrep");
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .filter_map(|pid| pid.parse().ok())
        .collect()
}

fn signal_process_group(pid: u32, signal: &str) {
    let _ = Command::new("kill")
        .args([signal, "--", &format!("-{pid}")])
        .status();
}

fn assert_no_residual(pid: u32) {
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "fixture pid {pid} still exists"
    );
    let leftover = pgroup_members(pid);
    assert!(
        leftover.is_empty(),
        "residual process group {pid}: {leftover:?}"
    );
}

fn inspect_status(status: ExitStatus, pid: u32) -> ExitStatus {
    assert!(
        status.code().is_some() || status.signal().is_some(),
        "fixture pid {pid} produced no exit status"
    );
    status
}

fn wait_exit(child: &mut Child, until: Instant) -> Option<ExitStatus> {
    while Instant::now() < until {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => thread::sleep(Duration::from_millis(50)),
            Err(err) => panic!("wait fixture: {err}"),
        }
    }
    match child.try_wait() {
        Ok(status) => status,
        Err(err) => panic!("wait fixture: {err}"),
    }
}

fn reap(mut child: Child) -> ExitStatus {
    let pid = child.id();
    signal_process_group(pid, "-TERM");
    let term_deadline = Instant::now() + Duration::from_secs(5);
    let status = if let Some(status) = wait_exit(&mut child, term_deadline) {
        status
    } else {
        signal_process_group(pid, "-KILL");
        child.wait().expect("wait fixture after SIGKILL")
    };
    inspect_status(status, pid);
    assert_no_residual(pid);
    status
}

fn proc_is_zombie_or_gone(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return true;
    };
    let Some(after_comm) = stat.rsplit(')').next() else {
        return false;
    };
    after_comm.split_whitespace().next() == Some("Z")
}

fn reap_with_output(child: Child) -> Output {
    let pid = child.id();
    signal_process_group(pid, "-TERM");
    let term_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < term_deadline && !proc_is_zombie_or_gone(pid) {
        thread::sleep(Duration::from_millis(50));
    }
    if !proc_is_zombie_or_gone(pid) {
        signal_process_group(pid, "-KILL");
    }
    let output = child.wait_with_output().expect("wait fixture output");
    inspect_status(output.status, pid);
    assert_no_residual(pid);
    output
}

#[test]
fn http_success() {
    let mut fixture = Fixture::spawn("http");
    let (status, body) = http_get(&fixture.addr, "/health", fixture.deadline);
    assert_eq!(status, 200);
    assert!(body.contains("fixture-ok"));
    expect_clean_exit(&mut fixture);
}

#[test]
fn http_error_envelope() {
    let mut fixture = Fixture::spawn("error");
    let (status, body) = http_get(&fixture.addr, "/error", fixture.deadline);
    assert_eq!(status, 400);
    let envelope: ErrorEnvelope = serde_json::from_str(body.trim()).expect("envelope");
    envelope.validate().expect("validate");
    expect_clean_exit(&mut fixture);
}

#[test]
fn ws_heartbeat() {
    let mut fixture = Fixture::spawn("ws");
    let stream = connect_deadline(&fixture.addr, fixture.deadline);
    let url = format!("ws://{}/", fixture.addr);
    let request = url.into_client_request().expect("ws url");
    let (mut socket, _) = tungstenite::client(request, stream).expect("ws handshake");
    let message = socket.read().expect("ws read");
    assert_within_deadline(fixture.deadline, "ws read");
    let text = message.into_text().expect("text");
    decode_ws_message(&serde_json::from_str(&text).expect("json")).expect("ws contract");
    expect_clean_exit(&mut fixture);
}

#[test]
fn sse_log_events() {
    let mut fixture = Fixture::spawn("sse");
    let (_status, body) = http_get(&fixture.addr, "/sse", fixture.deadline);
    assert!(body.contains("log.chunk"));
    for line in body.lines() {
        if let Some(data) = line.strip_prefix("data: ") {
            decode_sse_event(&serde_json::from_str(data).expect("sse json")).expect("sse contract");
        }
    }
    expect_clean_exit(&mut fixture);
}

#[test]
fn hang_is_reaped() {
    let mut fixture = Fixture::spawn("hang");
    let pid = fixture.pid;
    assert!(Path::new(&format!("/proc/{pid}")).exists());
    let status = reap(fixture.take_child());
    assert!(
        !status.success(),
        "hang fixture must be signaled, got {status:?}"
    );
    assert_no_residual(pid);
}

#[test]
fn secret_is_redacted() {
    let deadline = Instant::now() + case_timeout();
    let child = Command::new(fixture_bin())
        .env("ORION_FIXTURE_MODE", "secret")
        .env("ORION_FIXTURE_SECRET", SECRET)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .expect("spawn");
    let pid = child.id();
    assert!(pid > 1, "fixture pid must be a real subprocess");
    struct Guard(Option<Child>);
    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(child) = self.0.take() {
                reap(child);
            }
        }
    }
    let mut guard = Guard(Some(child));
    thread::sleep(Duration::from_millis(200).min(remaining(deadline)));
    assert_within_deadline(deadline, "secret emit");
    let output = reap_with_output(guard.0.take().expect("child"));
    inspect_status(output.status, pid);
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
