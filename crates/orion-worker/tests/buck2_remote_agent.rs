use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use futures_util::StreamExt;
use orion_worker::config::WorkspaceBackend;
use orion_worker::coordinator::{
    CleanupStatus, ExecutorTaskRunner, FrameSink, LeaseBoundEmitter, TaskAssignment, TaskRunner,
    WorkspaceBackendRunner,
};
use orion_worker::executor::buck2_agent::{
    AgentErrorResponse, AgentExecEvent, AgentExecRequest, Buck2Agent, Buck2AgentConfig,
    CancelExecResponse, ReconcileRequest, ReconcileResponse,
};
use orion_worker::executor::buck2_remote::{RemoteBuck2Config, RemoteBuck2Executor};
use orion_worker::executor::chunker::{
    DEFAULT_MAX_CHUNK_BYTES, DEFAULT_MAX_TOTAL_OUTPUT_BYTES, OUTPUT_TRUNCATION_NOTICE,
    OutputChunker, OutputChunkerConfig,
};
use orion_worker::executor::{BuildExecutor, ExecError, ExecutionEvent, ExecutionRequest};
use orion_worker::libra::CancellationToken;
use orion_worker::workspace::WorkspaceManager;
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use tokio::task::JoinHandle;
use url::Url;
use uuid::Uuid;

const REMOTE_EXEC_TEST_TIMEOUT: Duration = Duration::from_secs(30);

struct TestAgentServer {
    agent: Arc<Buck2Agent>,
    base_url: Url,
    handle: JoinHandle<()>,
}

impl TestAgentServer {
    async fn start(config: Buck2AgentConfig) -> Self {
        let agent = Buck2Agent::start(config).expect("start Buck2Agent");
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind agent listener");
        let addr = listener.local_addr().expect("agent local_addr");
        let router = Arc::clone(&agent).router();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let base_url = Url::parse(&format!("http://{addr}/")).expect("valid agent url");
        Self {
            agent,
            base_url,
            handle,
        }
    }

    async fn shutdown(self) {
        self.handle.abort();
        let _ = self.handle.await;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Arc::strong_count(&self.agent) > 1 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        drop(self.agent);
    }
}

fn write_stub_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, body).expect("write stub script");
    let mut perms = fs::metadata(&path).expect("stub metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).expect("chmod +x stub");
    path
}

fn make_agent_config(state_root: PathBuf, buck2_bin: PathBuf) -> Buck2AgentConfig {
    let mut cfg = Buck2AgentConfig::new(state_root);
    cfg.buck2_bin = buck2_bin;
    cfg.cancel_sigterm_grace = Duration::from_millis(250);
    cfg.cancel_total_timeout = Duration::from_secs(5);
    cfg.reconcile_drain_timeout = Duration::from_secs(10);
    cfg
}

fn make_exec_request(
    attempt_id: &str,
    attempt_iso: &str,
    workdir: PathBuf,
    targets: Vec<&str>,
    timeout: Duration,
) -> ExecutionRequest {
    ExecutionRequest {
        operation: Default::default(),
        compile_scope: None,
        attempt_id: attempt_id.to_owned(),
        attempt_iso: attempt_iso.to_owned(),
        workdir,
        targets: targets.into_iter().map(str::to_owned).collect(),
        timeout,
    }
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    pred()
}

fn pid_exists(pid: i32) -> bool {
    // SAFETY: kill(pid, 0) only probes process existence.
    let rc = unsafe { libc::kill(pid, 0) };
    if rc == 0 {
        true
    } else {
        let err = std::io::Error::last_os_error();
        err.raw_os_error() != Some(libc::ESRCH)
    }
}

fn collect_output_chunks(mut rx: mpsc::Receiver<ExecutionEvent>) -> JoinHandle<Vec<String>> {
    tokio::spawn(async move {
        let mut out = Vec::new();
        while let Some(ev) = rx.recv().await {
            if let ExecutionEvent::OutputChunk(s) = ev {
                out.push(s);
            }
        }
        out
    })
}

#[tokio::test]
async fn chunker_enforces_size_flush_latency_and_utf8_boundaries() {
    let chunker = OutputChunker::new(OutputChunkerConfig {
        max_chunk_bytes: DEFAULT_MAX_CHUNK_BYTES,
        flush_interval: Duration::from_millis(150),
        max_total_bytes: DEFAULT_MAX_TOTAL_OUTPUT_BYTES,
    })
    .expect("valid chunker config");

    let (mut out_w, out_r) = tokio::io::duplex(4096);
    let (mut err_w, err_r) = tokio::io::duplex(4096);
    let (tx, mut rx) = mpsc::channel::<String>(64);

    let pump = tokio::spawn(async move { chunker.pump_pipes(out_r, err_r, tx).await });

    // Split a 4-byte UTF-8 emoji and 3-byte CJK character across writes while concurrently
    // interleaving stderr writes (verifies independent per-stream UTF-8 carry buffers!).
    let cjk = "你好🚀".as_bytes();
    out_w.write_all(&cjk[..2]).await.expect("write out part 1");
    err_w.write_all(b"ERR_MID").await.expect("write err mid");
    err_w
        .write_all(&[0xff, b'!'])
        .await
        .expect("write err invalid byte");
    out_w.write_all(&cjk[2..7]).await.expect("write out part 2");
    out_w.write_all(&cjk[7..]).await.expect("write out part 3");

    // Verify buffered partial output flushes within <= 250ms while pipes remain open!
    let start = Instant::now();
    let first_chunk = tokio::time::timeout(Duration::from_millis(250), rx.recv())
        .await
        .expect("partial output must flush within <= 250ms")
        .expect("chunk received");
    let elapsed = start.elapsed();
    assert!(
        elapsed <= Duration::from_millis(250),
        "flush latency {elapsed:?} exceeded 250ms"
    );
    assert!(!first_chunk.is_empty());
    assert!(first_chunk.len() <= DEFAULT_MAX_CHUNK_BYTES);

    // Write a 24 KiB payload of multi-byte characters and close both pipes.
    let big_utf8 = "漢".repeat(9000); // 27,000 bytes
    out_w
        .write_all(big_utf8.as_bytes())
        .await
        .expect("write big utf8");
    drop(out_w);
    drop(err_w);

    let mut all_chunks = vec![first_chunk];
    while let Some(chunk) = rx.recv().await {
        assert!(!chunk.is_empty(), "emitted chunks must be non-empty");
        assert!(
            chunk.len() <= DEFAULT_MAX_CHUNK_BYTES,
            "chunk size {} exceeded 8 KiB",
            chunk.len()
        );
        all_chunks.push(chunk);
    }

    let stats = pump.await.expect("pump join").expect("pump ok");
    assert!(!stats.truncated);
    let combined = all_chunks.concat();
    assert!(
        combined.contains("你好🚀"),
        "multi-byte UTF-8 corrupted: {combined:?}"
    );
    assert!(
        combined.contains("ERR_MID\u{FFFD}!"),
        "lossy UTF-8 replacement missing"
    );
    assert!(
        combined.contains(&big_utf8),
        "27 KiB multi-byte payload missing"
    );
}

#[tokio::test]
async fn output_cap_drains_without_deadlock() {
    // Part A: Full 64 MiB production cap test with 65 MiB across concurrent stdout & stderr.
    let chunker = OutputChunker::with_defaults();
    let (mut out_w, out_r) = tokio::io::duplex(64 * 1024);
    let (mut err_w, err_r) = tokio::io::duplex(64 * 1024);
    let (tx, mut rx) = mpsc::channel::<String>(32);

    let pump = tokio::spawn(async move { chunker.pump_pipes(out_r, err_r, tx).await });

    let out_bytes: usize = 33 * 1024 * 1024;
    let err_bytes: usize = 32 * 1024 * 1024;
    let out_writer = tokio::spawn(async move {
        let block = vec![b'A'; 64 * 1024];
        let mut remaining = out_bytes;
        while remaining > 0 {
            let n = remaining.min(block.len());
            out_w
                .write_all(&block[..n])
                .await
                .expect("write 33 MiB stdout");
            remaining -= n;
        }
        out_w.shutdown().await.expect("shutdown stdout");
    });
    let err_writer = tokio::spawn(async move {
        let block = vec![b'B'; 64 * 1024];
        let mut remaining = err_bytes;
        while remaining > 0 {
            let n = remaining.min(block.len());
            err_w
                .write_all(&block[..n])
                .await
                .expect("write 32 MiB stderr");
            remaining -= n;
        }
        err_w.shutdown().await.expect("shutdown stderr");
    });

    let consumer = tokio::spawn(async move {
        let mut total_received: u64 = 0;
        let mut notice_count: usize = 0;
        while let Some(chunk) = rx.recv().await {
            assert!(!chunk.is_empty(), "empty chunk emitted");
            assert!(
                chunk.len() <= DEFAULT_MAX_CHUNK_BYTES,
                "chunk size {} > 8 KiB",
                chunk.len()
            );
            if chunk == OUTPUT_TRUNCATION_NOTICE {
                notice_count += 1;
            } else {
                total_received += chunk.len() as u64;
            }
        }
        (total_received, notice_count)
    });

    tokio::time::timeout(Duration::from_secs(30), async {
        out_writer.await.expect("out_writer join");
        err_writer.await.expect("err_writer join");
    })
    .await
    .expect("writers must not deadlock when draining 65 MiB > 64 MiB cap");

    let stats = tokio::time::timeout(Duration::from_secs(10), pump)
        .await
        .expect("pump timeout")
        .expect("pump join")
        .expect("pump ok");
    let (total_received, notice_count) = consumer.await.expect("consumer join");

    assert_eq!(stats.total_bytes_read, (out_bytes + err_bytes) as u64);
    assert!(stats.truncated, "65 MiB must trigger 64 MiB truncation");
    assert_eq!(stats.emitted_bytes, DEFAULT_MAX_TOTAL_OUTPUT_BYTES);
    assert_eq!(total_received, DEFAULT_MAX_TOTAL_OUTPUT_BYTES);
    assert_eq!(notice_count, 1, "must emit exactly one truncation notice");

    // Part B: End-to-end RemoteBuck2Executor + real Buck2Agent draining noisy output past cap.
    let tmp = TempDir::new().expect("tempdir");
    let state_root = tmp.path().join("agent-state");
    let workdir = tmp.path().join("work");
    fs::create_dir_all(&workdir).expect("mkdir workdir");
    let stub = write_stub_script(
        tmp.path(),
        "noisy-buck2.sh",
        r#"#!/usr/bin/env bash
set -euo pipefail
iso="$2"
mkdir -p "buck-out/${iso}"
head -c 131072 /dev/zero | tr '\0' 'X'
echo ""
echo "DONE_MARKER" >&2
"#,
    );

    let server = TestAgentServer::start(make_agent_config(state_root.clone(), stub)).await;
    let mut cfg = RemoteBuck2Config::new(server.base_url.clone(), 1);
    cfg.chunker_config = OutputChunkerConfig {
        max_chunk_bytes: 4096,
        flush_interval: Duration::from_millis(100),
        max_total_bytes: 32 * 1024,
    };
    let executor = RemoteBuck2Executor::new(cfg).expect("new remote executor");
    executor.reconcile_startup(1).await.expect("reconcile ok");

    let (ev_tx, ev_rx) = mpsc::channel(16);
    let collector = collect_output_chunks(ev_rx);
    let outcome = executor
        .execute(
            make_exec_request(
                "att-cap-1",
                "iso-cap-1",
                workdir.clone(),
                vec!["//app:noisy"],
                Duration::from_secs(15),
            ),
            ev_tx,
            CancellationToken::new(),
        )
        .await
        .expect("noisy execution must drain cleanly to Exit");
    assert!(outcome.success);
    assert_eq!(outcome.exit_code, Some(0));

    let chunks = collector.await.expect("collector join");
    let mut notice_hits = 0usize;
    let mut payload_bytes = 0usize;
    for c in &chunks {
        assert!(!c.is_empty());
        assert!(c.len() <= 4096);
        if c == OUTPUT_TRUNCATION_NOTICE {
            notice_hits += 1;
        } else {
            payload_bytes += c.len();
        }
    }
    assert_eq!(
        notice_hits, 1,
        "remote executor must emit single truncation notice"
    );
    assert_eq!(payload_bytes, 32 * 1024);
    assert!(!workdir.join("buck-out/iso-cap-1").exists());
    assert!(!state_root.join("iso-cap-1").exists());

    server.shutdown().await;

    // Part C: An OPEN, non-reading receiver MUST NOT deadlock pipe draining to EOF past cap!
    let stalled_chunker = OutputChunker::new(OutputChunkerConfig {
        max_chunk_bytes: 4096,
        flush_interval: Duration::from_millis(50),
        max_total_bytes: 256 * 1024,
    })
    .expect("valid chunker config");
    let (mut s_out_w, s_out_r) = tokio::io::duplex(16 * 1024);
    let (mut s_err_w, s_err_r) = tokio::io::duplex(16 * 1024);
    let (stalled_tx, _stalled_rx_kept_open) = mpsc::channel::<String>(2);
    let stalled_pump = tokio::spawn(async move {
        stalled_chunker
            .pump_pipes(s_out_r, s_err_r, stalled_tx)
            .await
    });

    let w1 = tokio::spawn(async move {
        let block = vec![b'S'; 16 * 1024];
        for _ in 0..32 {
            s_out_w.write_all(&block).await.expect("write 512 KiB");
        }
        s_out_w.shutdown().await.expect("shutdown");
    });
    let w2 = tokio::spawn(async move {
        let block = vec![b'E'; 16 * 1024];
        for _ in 0..32 {
            s_err_w.write_all(&block).await.expect("write 512 KiB");
        }
        s_err_w.shutdown().await.expect("shutdown");
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        w1.await.expect("w1");
        w2.await.expect("w2");
    })
    .await
    .expect("open stalled receiver must not deadlock pipe writers");
    let stalled_stats = tokio::time::timeout(Duration::from_secs(5), stalled_pump)
        .await
        .expect("stalled pump timeout")
        .expect("stalled pump join")
        .expect("stalled pump ok");
    assert_eq!(stalled_stats.total_bytes_read, 1024 * 1024);
    assert!(stalled_stats.truncated);
    assert!(stalled_stats.dropped_chunks > 0);
}

#[tokio::test]
async fn remote_executor_streams_success_and_failure_with_clean_dirs() {
    let tmp = TempDir::new().expect("tempdir");
    let state_root = tmp.path().join("agent-state");
    let workdir = tmp.path().join("work");
    fs::create_dir_all(&workdir).expect("mkdir workdir");
    let stub = write_stub_script(
        tmp.path(),
        "stub-buck2.sh",
        r#"#!/usr/bin/env bash
set -euo pipefail
iso="$2"
target="${@: -1}"
mkdir -p "buck-out/${iso}"
echo "artifact" > "buck-out/${iso}/out.txt"
echo "state" > "${HOME}/state.txt"
echo "stdout for ${target}"
echo "stderr for ${target}" >&2
if [[ "${target}" == "//app:fail" ]]; then
  exit 42
fi
"#,
    );

    let server = TestAgentServer::start(make_agent_config(state_root.clone(), stub)).await;
    let executor = RemoteBuck2Executor::new(RemoteBuck2Config::new(server.base_url.clone(), 1))
        .expect("new executor");
    let rec = executor.reconcile_startup(1).await.expect("reconcile ok");
    assert_eq!(rec.status, "clean");
    assert_eq!(rec.agent_epoch, 1);
    assert_eq!(executor.current_agent_epoch().await, Some(1));

    // Success case
    let (ev_tx, ev_rx) = mpsc::channel(32);
    let collector = collect_output_chunks(ev_rx);
    let ok_outcome = executor
        .execute(
            make_exec_request(
                "att-ok-1",
                "iso-ok-1",
                workdir.clone(),
                vec!["//app:ok"],
                REMOTE_EXEC_TEST_TIMEOUT,
            ),
            ev_tx,
            CancellationToken::new(),
        )
        .await
        .expect("ok exec");
    assert!(ok_outcome.success);
    assert_eq!(ok_outcome.exit_code, Some(0));
    assert!(!ok_outcome.cancelled);
    assert!(!ok_outcome.timed_out);
    let combined = collector.await.expect("join").concat();
    assert!(combined.contains("stdout for //app:ok"));
    assert!(combined.contains("stderr for //app:ok"));
    assert!(!workdir.join("buck-out/iso-ok-1").exists());
    assert!(!state_root.join("iso-ok-1").exists());

    // Non-zero exit case
    let (ev_tx2, ev_rx2) = mpsc::channel(32);
    let collector2 = collect_output_chunks(ev_rx2);
    let fail_outcome = executor
        .execute(
            make_exec_request(
                "att-fail-1",
                "iso-fail-1",
                workdir.clone(),
                vec!["//app:fail"],
                REMOTE_EXEC_TEST_TIMEOUT,
            ),
            ev_tx2,
            CancellationToken::new(),
        )
        .await
        .expect("non-zero exit with clean cleanup returns ExecutionOutcome");
    assert!(!fail_outcome.success);
    assert_eq!(fail_outcome.exit_code, Some(42));
    let combined2 = collector2.await.expect("join").concat();
    assert!(combined2.contains("stdout for //app:fail"));
    assert!(!workdir.join("buck-out/iso-fail-1").exists());
    assert!(!state_root.join("iso-fail-1").exists());

    server.shutdown().await;
}

#[tokio::test]
async fn cancel_and_timeout_call_agent_cancel_and_leave_zero_residual_dirs() {
    let tmp = TempDir::new().expect("tempdir");
    let state_root = tmp.path().join("agent-state");
    let workdir = tmp.path().join("work");
    fs::create_dir_all(&workdir).expect("mkdir workdir");
    let child_pid_file = tmp.path().join("child.pid");

    let stub = write_stub_script(
        tmp.path(),
        "sleep-buck2.sh",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
iso="$2"
mkdir -p "buck-out/${{iso}}"
echo "busy" > "buck-out/${{iso}}/artifact"
echo "state" > "${{HOME}}/state"
sleep 60 &
child_pid=$!
echo "${{child_pid}}" > "{}"
echo "READY"
wait "${{child_pid}}"
"#,
            child_pid_file.display()
        ),
    );

    let server = TestAgentServer::start(make_agent_config(state_root.clone(), stub)).await;
    let executor = RemoteBuck2Executor::new(RemoteBuck2Config::new(server.base_url.clone(), 1))
        .expect("new executor");
    executor.reconcile_startup(1).await.expect("reconcile ok");

    // Case A: CancellationToken triggers /cancel, kills whole PGID, cleans both dirs.
    let cancel = CancellationToken::new();
    let cancel_clone = cancel.clone();
    let (ev_tx, mut ev_rx) = mpsc::channel(32);
    let waiter = tokio::spawn(async move {
        while let Some(ev) = ev_rx.recv().await {
            if let ExecutionEvent::OutputChunk(s) = ev
                && s.contains("READY")
            {
                cancel_clone.cancel();
            }
        }
    });

    let outcome = executor
        .execute(
            make_exec_request(
                "att-cancel-1",
                "iso-cancel-1",
                workdir.clone(),
                vec!["//app:slow"],
                Duration::from_secs(60),
            ),
            ev_tx,
            cancel,
        )
        .await
        .expect("confirmed cancel returns ExecutionOutcome");
    waiter.await.expect("waiter join");
    assert!(!outcome.success);
    assert!(outcome.cancelled);
    assert!(!outcome.timed_out);

    let child_pid: i32 = fs::read_to_string(&child_pid_file)
        .expect("read child pid")
        .trim()
        .parse()
        .expect("parse child pid");
    assert!(
        wait_until(Duration::from_secs(10), || !pid_exists(child_pid)),
        "descendant pid {child_pid} must be dead after /cancel"
    );
    assert!(!workdir.join("buck-out/iso-cancel-1").exists());
    assert!(!state_root.join("iso-cancel-1").exists());

    // Case B: Execution timeout triggers /cancel and cleans both dirs.
    let (ev_tx2, _ev_rx2) = mpsc::channel(32);
    let timeout_outcome = executor
        .execute(
            make_exec_request(
                "att-timeout-1",
                "iso-timeout-1",
                workdir.clone(),
                vec!["//app:slow"],
                Duration::from_millis(450),
            ),
            ev_tx2,
            CancellationToken::new(),
        )
        .await
        .expect("confirmed timeout cancel returns ExecutionOutcome");
    assert!(!timeout_outcome.success);
    assert!(timeout_outcome.cancelled);
    assert!(timeout_outcome.timed_out);
    assert!(!workdir.join("buck-out/iso-timeout-1").exists());
    assert!(!state_root.join("iso-timeout-1").exists());

    server.shutdown().await;
}

#[derive(Clone)]
struct BrokenStreamProxyState {
    upstream: Url,
    client: reqwest::Client,
    fail_cancel: Arc<AtomicBool>,
    cancel_calls: Arc<AtomicUsize>,
}

async fn proxy_reconcile(
    State(st): State<BrokenStreamProxyState>,
    Json(req): Json<ReconcileRequest>,
) -> Response {
    let url = st.upstream.join("v1/reconcile").expect("join");
    let resp = st
        .client
        .post(url)
        .json(&req)
        .send()
        .await
        .expect("upstream reconcile");
    let status = StatusCode::from_u16(resp.status().as_u16()).expect("status");
    let bytes = resp.bytes().await.expect("bytes");
    (status, [(header::CONTENT_TYPE, "application/json")], bytes).into_response()
}

async fn proxy_exec_truncate(
    State(st): State<BrokenStreamProxyState>,
    Json(req): Json<AgentExecRequest>,
) -> Response {
    let url = st.upstream.join("v1/exec").expect("join");
    let resp = st
        .client
        .post(url)
        .json(&req)
        .send()
        .await
        .expect("upstream exec");
    let status = StatusCode::from_u16(resp.status().as_u16()).expect("status");
    let mut upstream_stream = resp.bytes_stream();

    // Forward ONLY the first chunk (contains stdout before Exit) then abruptly close the stream!
    let (tx, rx) = mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(4);
    tokio::spawn(async move {
        if let Some(Ok(first)) = upstream_stream.next().await {
            let _ = tx.send(Ok(first)).await;
        }
        // Drop tx immediately -> premature EOF before AgentExecEvent::Exit!
    });

    let body_stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    let body = Body::from_stream(body_stream);
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/x-ndjson")
        .body(body)
        .expect("build truncated response")
}

async fn proxy_cancel(
    State(st): State<BrokenStreamProxyState>,
    AxumPath(exec_id): AxumPath<String>,
) -> Response {
    st.cancel_calls.fetch_add(1, Ordering::AcqRel);
    if st.fail_cancel.load(Ordering::Acquire) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(AgentErrorResponse {
                code: "DEGRADED_PRESERVED".to_owned(),
                message: "simulated /cancel failure".to_owned(),
            }),
        )
            .into_response();
    }
    let url = st
        .upstream
        .join(&format!("v1/exec/{exec_id}/cancel"))
        .expect("join");
    let resp = st.client.post(url).send().await.expect("upstream cancel");
    let status = StatusCode::from_u16(resp.status().as_u16()).expect("status");
    let bytes = resp.bytes().await.expect("bytes");
    (status, [(header::CONTENT_TYPE, "application/json")], bytes).into_response()
}

#[tokio::test]
async fn broken_stream_and_cleanup_failure_fail_closed() {
    // 1) Inject <cwd>/buck-out/<iso> deletion failure (stub exits 0!) -> CleanupFailedDegraded
    //    AND restarting Buck2Agent still blocks reconcile_startup with DEGRADED_PRESERVED.
    {
        let tmp = TempDir::new().expect("tempdir");
        let state_root = tmp.path().join("agent-state");
        let workdir = tmp.path().join("work");
        fs::create_dir_all(&workdir).expect("mkdir workdir");
        let stub = write_stub_script(
            tmp.path(),
            "lock-buckout.sh",
            r#"#!/usr/bin/env bash
set -euo pipefail
iso="$2"
mkdir -p "buck-out/${iso}/locked"
echo "undeletable" > "buck-out/${iso}/locked/file"
chmod 0500 "buck-out/${iso}/locked"
echo "build succeeded before cleanup failure"
exit 0
"#,
        );

        let server =
            TestAgentServer::start(make_agent_config(state_root.clone(), stub.clone())).await;
        let executor = RemoteBuck2Executor::new(RemoteBuck2Config::new(server.base_url.clone(), 1))
            .expect("new executor");
        executor.reconcile_startup(1).await.expect("reconcile ok");

        let (ev_tx, _ev_rx) = mpsc::channel(16);
        let err = executor
            .execute(
                make_exec_request(
                    "att-lock-buckout",
                    "iso-lock-buckout",
                    workdir.clone(),
                    vec!["//app:ok"],
                    REMOTE_EXEC_TEST_TIMEOUT,
                ),
                ev_tx,
                CancellationToken::new(),
            )
            .await
            .expect_err("buck-out cleanup failure MUST NEVER return Ok(success=true)");
        assert!(
            matches!(err, ExecError::CleanupFailedDegraded { .. }),
            "expected CleanupFailedDegraded, got {err:?}"
        );
        assert!(err.requires_workspace_preservation_and_degrade());

        // Restart Buck2Agent on the same state_root and confirm DEGRADED_PRESERVED persists!
        server.shutdown().await;
        let restarted = TestAgentServer::start(make_agent_config(state_root.clone(), stub)).await;
        let executor2 =
            RemoteBuck2Executor::new(RemoteBuck2Config::new(restarted.base_url.clone(), 2))
                .expect("new executor2");
        let rec_err = executor2
            .reconcile_startup(2)
            .await
            .expect_err("restarted degraded agent must reject reconcile_startup");
        assert!(
            matches!(rec_err, ExecError::Degraded { ref reason } if reason.contains("DEGRADED_PRESERVED")),
            "expected DEGRADED_PRESERVED, got {rec_err:?}"
        );
        restarted.shutdown().await;

        // Restore permissions so TempDir cleans cleanly.
        let locked_dir = workdir.join("buck-out/iso-lock-buckout/locked");
        if locked_dir.exists() {
            let _ = fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o700));
        }
    }

    // 2) Inject <state_root>/<iso> deletion failure (stub exits 0!) -> CleanupFailedDegraded
    //    AND restarting Buck2Agent still blocks reconcile_startup with DEGRADED_PRESERVED.
    {
        let tmp = TempDir::new().expect("tempdir");
        let state_root = tmp.path().join("agent-state");
        let workdir = tmp.path().join("work");
        fs::create_dir_all(&workdir).expect("mkdir workdir");
        let stub = write_stub_script(
            tmp.path(),
            "lock-stateroot.sh",
            r#"#!/usr/bin/env bash
set -euo pipefail
mkdir -p "${HOME}/locked"
echo "undeletable" > "${HOME}/locked/file"
chmod 0500 "${HOME}/locked"
echo "build succeeded before state_root cleanup failure"
exit 0
"#,
        );

        let server =
            TestAgentServer::start(make_agent_config(state_root.clone(), stub.clone())).await;
        let executor = RemoteBuck2Executor::new(RemoteBuck2Config::new(server.base_url.clone(), 1))
            .expect("new executor");
        executor.reconcile_startup(1).await.expect("reconcile ok");

        let (ev_tx, _ev_rx) = mpsc::channel(16);
        let err = executor
            .execute(
                make_exec_request(
                    "att-lock-state",
                    "iso-lock-state",
                    workdir.clone(),
                    vec!["//app:ok"],
                    REMOTE_EXEC_TEST_TIMEOUT,
                ),
                ev_tx,
                CancellationToken::new(),
            )
            .await
            .expect_err("state_root cleanup failure MUST NEVER return Ok(success=true)");
        assert!(
            matches!(err, ExecError::CleanupFailedDegraded { .. }),
            "expected CleanupFailedDegraded, got {err:?}"
        );

        // Restart Buck2Agent on the same state_root and confirm DEGRADED_PRESERVED persists!
        server.shutdown().await;
        let restarted = TestAgentServer::start(make_agent_config(state_root.clone(), stub)).await;
        let executor2 =
            RemoteBuck2Executor::new(RemoteBuck2Config::new(restarted.base_url.clone(), 2))
                .expect("new executor2");
        let rec_err = executor2
            .reconcile_startup(2)
            .await
            .expect_err("restarted degraded agent must reject reconcile_startup");
        assert!(
            matches!(rec_err, ExecError::Degraded { ref reason } if reason.contains("DEGRADED_PRESERVED")),
            "expected DEGRADED_PRESERVED, got {rec_err:?}"
        );
        restarted.shutdown().await;

        let locked_dir = state_root.join("iso-lock-state/locked");
        if locked_dir.exists() {
            let _ = fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o700));
        }
    }

    // 3) Premature NDJSON EOF mid-stream:
    //    3a) /cancel succeeds (200 cleanup_ok=true) -> ConfirmedFailure + both dirs cleaned.
    //    3b) /cancel fails (500) -> UnconfirmedStop (fail-closed workspace preservation).
    {
        let tmp = TempDir::new().expect("tempdir");
        let state_root = tmp.path().join("agent-state");
        let workdir = tmp.path().join("work");
        fs::create_dir_all(&workdir).expect("mkdir workdir");
        let stub = write_stub_script(
            tmp.path(),
            "stream-slow.sh",
            r#"#!/usr/bin/env bash
set -euo pipefail
iso="$2"
mkdir -p "buck-out/${iso}"
echo "busy" > "buck-out/${iso}/file"
echo "busy" > "${HOME}/file"
echo "LINE_ONE_BEFORE_CUT"
sleep 30
"#,
        );

        let agent_server =
            TestAgentServer::start(make_agent_config(state_root.clone(), stub)).await;
        let fail_cancel = Arc::new(AtomicBool::new(false));
        let cancel_calls = Arc::new(AtomicUsize::new(0));
        let proxy_state = BrokenStreamProxyState {
            upstream: agent_server.base_url.clone(),
            client: reqwest::Client::builder()
                .no_proxy()
                .build()
                .expect("client"),
            fail_cancel: Arc::clone(&fail_cancel),
            cancel_calls: Arc::clone(&cancel_calls),
        };
        let proxy_router = Router::new()
            .route("/v1/reconcile", post(proxy_reconcile))
            .route("/v1/exec", post(proxy_exec_truncate))
            .route("/v1/exec/{exec_id}/cancel", post(proxy_cancel))
            .with_state(proxy_state);
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind proxy");
        let proxy_addr = listener.local_addr().expect("proxy addr");
        let proxy_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, proxy_router).await;
        });
        let proxy_url = Url::parse(&format!("http://{proxy_addr}/")).expect("proxy url");

        let mut remote_cfg = RemoteBuck2Config::new(proxy_url, 1);
        remote_cfg.cancel_timeout = REMOTE_EXEC_TEST_TIMEOUT;
        let executor = RemoteBuck2Executor::new(remote_cfg).expect("new remote executor");
        executor.reconcile_startup(1).await.expect("reconcile ok");

        // 3a: Premature EOF -> /cancel 200 -> ConfirmedFailure + both dirs cleaned
        let (ev_tx, _ev_rx) = mpsc::channel(16);
        let err_confirmed = executor
            .execute(
                make_exec_request(
                    "att-eof-ok",
                    "iso-eof-ok",
                    workdir.clone(),
                    vec!["//app:slow"],
                    REMOTE_EXEC_TEST_TIMEOUT,
                ),
                ev_tx,
                CancellationToken::new(),
            )
            .await
            .expect_err("premature EOF must fail");
        assert!(
            matches!(err_confirmed, ExecError::ConfirmedFailure { .. }),
            "expected ConfirmedFailure after /cancel 200, got {err_confirmed:?}"
        );
        assert_eq!(cancel_calls.load(Ordering::Acquire), 1);
        assert!(!workdir.join("buck-out/iso-eof-ok").exists());
        assert!(!state_root.join("iso-eof-ok").exists());

        // 3b: Premature EOF -> /cancel returns 500 -> UnconfirmedStop!
        fail_cancel.store(true, Ordering::Release);
        let (ev_tx2, _ev_rx2) = mpsc::channel(16);
        let err_unconfirmed = executor
            .execute(
                make_exec_request(
                    "att-eof-unconfirmed",
                    "iso-eof-unconfirmed",
                    workdir.clone(),
                    vec!["//app:slow"],
                    REMOTE_EXEC_TEST_TIMEOUT,
                ),
                ev_tx2,
                CancellationToken::new(),
            )
            .await
            .expect_err("premature EOF with failed /cancel must return UnconfirmedStop");
        assert!(
            matches!(err_unconfirmed, ExecError::UnconfirmedStop { .. }),
            "expected UnconfirmedStop, got {err_unconfirmed:?}"
        );
        assert!(err_unconfirmed.requires_workspace_preservation_and_degrade());
        assert_eq!(cancel_calls.load(Ordering::Acquire), 2);

        // Clean up the background exec directly on the real agent before shutting down.
        let _ = agent_server.agent.cancel_exec("att-eof-unconfirmed").await;
        proxy_handle.abort();
        let _ = proxy_handle.await;
        agent_server.shutdown().await;
    }
}

#[tokio::test]
async fn stale_reconcile_boot_seq_and_stale_exec_session_rejected_with_409() {
    let tmp = TempDir::new().expect("tempdir");
    let state_root = tmp.path().join("agent-state");
    let workdir = tmp.path().join("work");
    fs::create_dir_all(&workdir).expect("mkdir workdir");
    let marker = tmp.path().join("ran.log");

    let stub = write_stub_script(
        tmp.path(),
        "marker-buck2.sh",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
iso="$2"
echo "${{iso}}" >> "{}"
echo "ok ${{iso}}"
"#,
            marker.display()
        ),
    );

    let server = TestAgentServer::start(make_agent_config(state_root, stub)).await;

    // Worker A (boot_seq=1) reconciles and gets epoch=1
    let worker_a = RemoteBuck2Executor::new(RemoteBuck2Config::new(server.base_url.clone(), 1))
        .expect("worker A");
    let rec_a = worker_a.reconcile_startup(1).await.expect("A reconcile ok");
    assert_eq!(rec_a.agent_epoch, 1);

    // Worker A (separate instance also reconciled at boot_seq=1 for testing late /v1/reconcile)
    let worker_old_reconcile =
        RemoteBuck2Executor::new(RemoteBuck2Config::new(server.base_url.clone(), 1))
            .expect("old reconcile client");

    // Worker B (boot_seq=2) reconciles and advances epoch=2
    let worker_b = RemoteBuck2Executor::new(RemoteBuck2Config::new(server.base_url.clone(), 2))
        .expect("worker B");
    let rec_b = worker_b.reconcile_startup(2).await.expect("B reconcile ok");
    assert_eq!(rec_b.agent_epoch, 2);

    // Late /v1/reconcile with stale worker_boot_seq=1 MUST fail closed with 409 STALE_RECONCILE_EPOCH
    let stale_rec_err = worker_old_reconcile
        .reconcile_startup(1)
        .await
        .expect_err("stale boot_seq reconcile must be rejected");
    assert!(
        matches!(
            stale_rec_err,
            ExecError::Degraded { ref reason }
                if reason.contains("409") && reason.contains("STALE_RECONCILE_EPOCH")
        ),
        "expected 409 STALE_RECONCILE_EPOCH, got {stale_rec_err:?}"
    );
    assert_eq!(worker_old_reconcile.current_agent_epoch().await, None);

    // Late /v1/exec from Worker A with old (session_A, epoch=1) MUST be rejected with 409
    // STALE_WORKER_SESSION without ever starting the stub binary!
    let (ev_tx, _ev_rx) = mpsc::channel(16);
    let stale_exec_err = worker_a
        .execute(
            make_exec_request(
                "att-stale-a",
                "iso-stale-a",
                workdir.clone(),
                vec!["//app:ok"],
                REMOTE_EXEC_TEST_TIMEOUT,
            ),
            ev_tx,
            CancellationToken::new(),
        )
        .await
        .expect_err("stale worker session exec must be rejected with 409");
    assert!(
        matches!(
            stale_exec_err,
            ExecError::Degraded { ref reason }
                if reason.contains("409") && reason.contains("STALE_WORKER_SESSION")
        ),
        "expected 409 STALE_WORKER_SESSION, got {stale_exec_err:?}"
    );
    assert!(
        !marker.exists(),
        "stale /v1/exec must never spawn stub binary"
    );

    // Worker B (active generation) executes normally!
    let (ev_tx_b, _ev_rx_b) = mpsc::channel(16);
    let ok_b = worker_b
        .execute(
            make_exec_request(
                "att-fresh-b",
                "iso-fresh-b",
                workdir,
                vec!["//app:ok"],
                REMOTE_EXEC_TEST_TIMEOUT,
            ),
            ev_tx_b,
            CancellationToken::new(),
        )
        .await
        .expect("active generation B must succeed");
    assert!(ok_b.success);
    let log = fs::read_to_string(&marker).expect("read marker");
    assert_eq!(log.trim(), "iso-fresh-b");

    server.shutdown().await;
}

#[tokio::test]
async fn reconcile_uses_stable_uuid_and_monotonic_reconcile_seq() {
    #[derive(Clone)]
    struct MockReconcileState {
        seen: Arc<AsyncMutex<Vec<ReconcileRequest>>>,
        fail_next: Arc<AtomicBool>,
    }

    async fn mock_reconcile(
        State(st): State<MockReconcileState>,
        Json(req): Json<ReconcileRequest>,
    ) -> Response {
        let mut seen = st.seen.lock().await;
        seen.push(req.clone());
        let epoch = seen.len() as u64;
        if st.fail_next.load(Ordering::Acquire) {
            return (
                StatusCode::CONFLICT,
                Json(AgentErrorResponse {
                    code: "REPLAYED_RECONCILE".to_owned(),
                    message: "simulated 409".to_owned(),
                }),
            )
                .into_response();
        }
        (
            StatusCode::OK,
            Json(ReconcileResponse {
                status: "clean".to_owned(),
                worker_boot_seq: req.worker_boot_seq,
                session_id: req.session_id,
                reconcile_seq: req.reconcile_seq,
                agent_epoch: epoch,
            }),
        )
            .into_response()
    }

    let state = MockReconcileState {
        seen: Arc::new(AsyncMutex::new(Vec::new())),
        fail_next: Arc::new(AtomicBool::new(false)),
    };
    let router = Router::new()
        .route("/v1/reconcile", post(mock_reconcile))
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let base_url = Url::parse(&format!("http://{addr}/")).expect("url");

    let executor =
        RemoteBuck2Executor::new(RemoteBuck2Config::new(base_url, 7)).expect("new executor");
    assert!(
        Uuid::parse_str(executor.session_id()).is_ok(),
        "default session_id must be a valid UUID"
    );

    let r1 = executor.reconcile_startup(7).await.expect("reconcile 1");
    let r2 = executor.reconcile_startup(7).await.expect("reconcile 2");
    assert_eq!(r1.reconcile_seq, 1);
    assert_eq!(r2.reconcile_seq, 2);
    assert_eq!(executor.current_agent_epoch().await, Some(2));

    // A failing reconcile must fail closed AND clear stored generation!
    state.fail_next.store(true, Ordering::Release);
    let err = executor
        .reconcile_startup(7)
        .await
        .expect_err("409 reconcile must fail");
    assert!(matches!(err, ExecError::Degraded { .. }));
    assert_eq!(executor.current_agent_epoch().await, None);

    let seen = state.seen.lock().await;
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[0].session_id, executor.session_id());
    assert_eq!(seen[1].session_id, executor.session_id());
    assert_eq!(seen[2].session_id, executor.session_id());
    assert_eq!(seen[0].reconcile_seq, 1);
    assert_eq!(seen[1].reconcile_seq, 2);
    assert_eq!(seen[2].reconcile_seq, 3);

    handle.abort();
    let _ = handle.await;
}

#[tokio::test]
async fn redirects_are_rejected_without_following() {
    #[derive(Clone)]
    struct RedirectState {
        target_hits: Arc<AtomicUsize>,
        redirect_reconcile: Arc<AtomicBool>,
        redirect_exec: Arc<AtomicBool>,
    }

    async fn handle_target(State(st): State<RedirectState>) -> StatusCode {
        st.target_hits.fetch_add(1, Ordering::AcqRel);
        StatusCode::OK
    }

    async fn handle_reconcile(
        State(st): State<RedirectState>,
        Json(req): Json<ReconcileRequest>,
    ) -> Response {
        if st.redirect_reconcile.load(Ordering::Acquire) {
            return (
                StatusCode::FOUND,
                [(header::LOCATION, HeaderValue::from_static("/target"))],
            )
                .into_response();
        }
        (
            StatusCode::OK,
            Json(ReconcileResponse {
                status: "clean".to_owned(),
                worker_boot_seq: req.worker_boot_seq,
                session_id: req.session_id,
                reconcile_seq: req.reconcile_seq,
                agent_epoch: 1,
            }),
        )
            .into_response()
    }

    async fn handle_exec(State(st): State<RedirectState>) -> Response {
        if st.redirect_exec.load(Ordering::Acquire) {
            return (
                StatusCode::FOUND,
                [(header::LOCATION, HeaderValue::from_static("/target"))],
            )
                .into_response();
        }
        // Return premature EOF so client invokes /cancel (which redirects).
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/x-ndjson")
            .body(Body::from("{\"event\":\"stdout\",\"data\":\"hi\"}\n"))
            .expect("body")
    }

    async fn handle_cancel() -> Response {
        (
            StatusCode::FOUND,
            [(header::LOCATION, HeaderValue::from_static("/target"))],
        )
            .into_response()
    }

    let st = RedirectState {
        target_hits: Arc::new(AtomicUsize::new(0)),
        redirect_reconcile: Arc::new(AtomicBool::new(true)),
        redirect_exec: Arc::new(AtomicBool::new(true)),
    };
    let router = Router::new()
        .route("/target", post(handle_target).get(handle_target))
        .route("/v1/reconcile", post(handle_reconcile))
        .route("/v1/exec", post(handle_exec))
        .route("/v1/exec/{exec_id}/cancel", post(handle_cancel))
        .with_state(st.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let base_url = Url::parse(&format!("http://{addr}/")).expect("url");

    let executor =
        RemoteBuck2Executor::new(RemoteBuck2Config::new(base_url, 1)).expect("new executor");

    // 1) /v1/reconcile 302 must fail closed without following
    let err_rec = executor
        .reconcile_startup(1)
        .await
        .expect_err("302 reconcile must fail");
    assert!(matches!(err_rec, ExecError::Degraded { ref reason } if reason.contains("302")));

    // Allow reconcile, test 302 on /v1/exec
    st.redirect_reconcile.store(false, Ordering::Release);
    executor.reconcile_startup(1).await.expect("reconcile ok");

    let tmp = TempDir::new().expect("tempdir");
    let (ev_tx, _ev_rx) = mpsc::channel(8);
    let err_exec = executor
        .execute(
            make_exec_request(
                "att-redir-exec",
                "iso-redir-exec",
                tmp.path().to_path_buf(),
                vec!["//app:ok"],
                Duration::from_secs(5),
            ),
            ev_tx,
            CancellationToken::new(),
        )
        .await
        .expect_err("302 exec must fail");
    assert!(matches!(err_exec, ExecError::Degraded { ref reason } if reason.contains("302")));

    // Allow exec stream (premature EOF) -> /cancel returns 302 -> UnconfirmedStop!
    st.redirect_exec.store(false, Ordering::Release);
    let (ev_tx2, _ev_rx2) = mpsc::channel(8);
    let err_cancel = executor
        .execute(
            make_exec_request(
                "att-redir-cancel",
                "iso-redir-cancel",
                tmp.path().to_path_buf(),
                vec!["//app:ok"],
                Duration::from_secs(5),
            ),
            ev_tx2,
            CancellationToken::new(),
        )
        .await
        .expect_err("302 cancel must return UnconfirmedStop");
    assert!(
        matches!(err_cancel, ExecError::UnconfirmedStop { ref reason } if reason.contains("302"))
    );

    assert_eq!(
        st.target_hits.load(Ordering::Acquire),
        0,
        "redirect target must NEVER be contacted"
    );

    handle.abort();
    let _ = handle.await;
}

#[tokio::test]
async fn oversized_ndjson_line_aborts_and_cancels_remote_exec() {
    #[derive(Clone)]
    struct OversizeState {
        cancel_hits: Arc<AtomicUsize>,
    }

    async fn handle_reconcile(Json(req): Json<ReconcileRequest>) -> Json<ReconcileResponse> {
        Json(ReconcileResponse {
            status: "clean".to_owned(),
            worker_boot_seq: req.worker_boot_seq,
            session_id: req.session_id,
            reconcile_seq: req.reconcile_seq,
            agent_epoch: 1,
        })
    }

    async fn handle_exec() -> Response {
        let huge = AgentExecEvent::Stdout {
            data: "Z".repeat(4096),
        };
        let line = format!("{}\n", serde_json::to_string(&huge).expect("serialize"));
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/x-ndjson")
            .body(Body::from(line))
            .expect("response")
    }

    async fn handle_cancel(
        State(st): State<OversizeState>,
        AxumPath(exec_id): AxumPath<String>,
    ) -> Json<CancelExecResponse> {
        st.cancel_hits.fetch_add(1, Ordering::AcqRel);
        Json(CancelExecResponse {
            exec_id,
            status: "cancelled".to_owned(),
            cleanup_ok: true,
        })
    }

    let st = OversizeState {
        cancel_hits: Arc::new(AtomicUsize::new(0)),
    };
    let router = Router::new()
        .route("/v1/reconcile", post(handle_reconcile))
        .route("/v1/exec", post(handle_exec))
        .route("/v1/exec/{exec_id}/cancel", post(handle_cancel))
        .with_state(st.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let mut cfg = RemoteBuck2Config::new(Url::parse(&format!("http://{addr}/")).expect("url"), 1);
    cfg.max_ndjson_line_bytes = 2048;
    let executor = RemoteBuck2Executor::new(cfg).expect("new executor");
    executor.reconcile_startup(1).await.expect("reconcile ok");

    let tmp = TempDir::new().expect("tempdir");
    let (ev_tx, _ev_rx) = mpsc::channel(8);
    let err = executor
        .execute(
            make_exec_request(
                "att-oversize",
                "iso-oversize",
                tmp.path().to_path_buf(),
                vec!["//app:ok"],
                Duration::from_secs(5),
            ),
            ev_tx,
            CancellationToken::new(),
        )
        .await
        .expect_err("oversized NDJSON line must fail");
    assert!(
        matches!(err, ExecError::ConfirmedFailure { ref reason } if reason.contains("exceeded limit")),
        "expected ConfirmedFailure on oversized line, got {err:?}"
    );
    assert_eq!(st.cancel_hits.load(Ordering::Acquire), 1);

    handle.abort();
    let _ = handle.await;
}

#[tokio::test]
async fn rejects_unreconciled_invalid_requests_and_bad_agent_urls() {
    for bad in [
        "ftp://127.0.0.1:8080/",
        "http://127.0.0.1:8080/subpath",
        "http://127.0.0.1:8080/?q=1",
        "http://user:pass@127.0.0.1:8080/",
    ] {
        let url = Url::parse(bad).expect("parse bad url");
        let err = RemoteBuck2Executor::new(RemoteBuck2Config::new(url, 1))
            .expect_err("bad agent base url must be rejected");
        assert!(matches!(err, ExecError::InvalidRequest { .. }));
    }

    let ok_url = Url::parse("http://127.0.0.1:9/").expect("url");
    let executor =
        RemoteBuck2Executor::new(RemoteBuck2Config::new(ok_url, 1)).expect("new executor");
    let tmp = TempDir::new().expect("tempdir");

    // Unreconciled execute fails closed with Degraded
    let (ev_tx, _ev_rx) = mpsc::channel(4);
    let err = executor
        .execute(
            make_exec_request(
                "att-unrec",
                "iso-unrec",
                tmp.path().to_path_buf(),
                vec!["//app:ok"],
                Duration::from_secs(5),
            ),
            ev_tx,
            CancellationToken::new(),
        )
        .await
        .expect_err("unreconciled execute must fail closed");
    assert!(matches!(err, ExecError::Degraded { .. }));

    // Local input validation rejects flag injection, path traversal iso, empty targets, relative workdir
    let bad_reqs = [
        make_exec_request(
            "att-1",
            "../escape",
            tmp.path().to_path_buf(),
            vec!["//app:ok"],
            Duration::from_secs(5),
        ),
        make_exec_request(
            "att-1",
            "iso-1",
            tmp.path().to_path_buf(),
            vec!["--help"],
            Duration::from_secs(5),
        ),
        make_exec_request(
            "att-1",
            "iso-1",
            tmp.path().to_path_buf(),
            vec![],
            Duration::from_secs(5),
        ),
        make_exec_request(
            "att-1",
            "iso-1",
            PathBuf::from("relative/dir"),
            vec!["//app:ok"],
            Duration::from_secs(5),
        ),
        make_exec_request(
            "att-1",
            "iso-1",
            tmp.path().to_path_buf(),
            vec!["//app:ok"],
            Duration::ZERO,
        ),
    ];
    for req in bad_reqs {
        let (tx, _rx) = mpsc::channel(4);
        let err = executor
            .execute(req, tx, CancellationToken::new())
            .await
            .expect_err("invalid request must be rejected");
        assert!(matches!(err, ExecError::InvalidRequest { .. }));
    }
}

struct RecordingSink {
    frames: Arc<AsyncMutex<Vec<orion_contracts::ws::WsMessage>>>,
}

#[async_trait::async_trait]
impl FrameSink for RecordingSink {
    async fn send_message(
        &self,
        msg: orion_contracts::ws::WsMessage,
    ) -> Result<(), orion_worker::ws::WsError> {
        self.frames.lock().await.push(msg);
        Ok(())
    }
}

#[tokio::test]
async fn coordinator_runner_preserves_workspace_on_remote_cleanup_failed_degraded() {
    let tmp = TempDir::new().expect("tempdir");
    let work_root = tmp.path().join("worker-root");
    let cache_root = tmp.path().join("worker-cache");
    let state_root = tmp.path().join("agent-state");
    fs::create_dir_all(&work_root).expect("mkdir work_root");
    fs::create_dir_all(&cache_root).expect("mkdir cache_root");

    let stub = write_stub_script(
        tmp.path(),
        "lock-buckout-coord.sh",
        r#"#!/usr/bin/env bash
set -euo pipefail
iso="$2"
mkdir -p "buck-out/${iso}/locked"
echo "undeletable" > "buck-out/${iso}/locked/file"
chmod 0500 "buck-out/${iso}/locked"
echo "pretend success"
exit 0
"#,
    );

    let server = TestAgentServer::start(make_agent_config(state_root, stub)).await;
    let executor = Arc::new(
        RemoteBuck2Executor::new(RemoteBuck2Config::new(server.base_url.clone(), 1))
            .expect("new executor"),
    );
    executor.reconcile_startup(1).await.expect("reconcile ok");

    let ws_mgr = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::Libra)
            .expect("new workspace manager"),
    );
    let runner = ExecutorTaskRunner::new(
        executor,
        WorkspaceBackendRunner::local(Arc::clone(&ws_mgr)),
        REMOTE_EXEC_TEST_TIMEOUT,
    );

    let assignment = TaskAssignment {
        operation: Default::default(),
        worker_id: "worker-coord-1".to_owned(),
        environment_id: "env-coord-1".to_owned(),
        attempt_id: "att-coord-cleanup-fail".to_owned(),
        task_id: "task-coord-1".to_owned(),
        lease_id: "lease-coord-1".to_owned(),
        targets: vec!["//app:ok".to_owned()],
        source: None,
    };

    let frames = Arc::new(AsyncMutex::new(Vec::new()));
    let sink: Arc<dyn FrameSink> = Arc::new(RecordingSink {
        frames: Arc::clone(&frames),
    });
    let emitter = LeaseBoundEmitter::new(&assignment, sink, Arc::new(AtomicBool::new(false)));
    let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(None);

    let outcome = runner.run(assignment.clone(), emitter, cancel_rx).await;
    assert!(
        !outcome.success,
        "CleanupFailedDegraded must NEVER allow TaskExecutionOutcome.success == true"
    );
    assert_eq!(outcome.exit_code, None);

    let cleanup = runner.cleanup(&assignment, None).await;
    assert!(
        matches!(cleanup, CleanupStatus::FailedDegraded { .. }),
        "expected FailedDegraded cleanup status, got {cleanup:?}"
    );

    // Shared workspace MUST be preserved on disk and recorded in .worker_dirty_workspaces.json!
    let attempt_dir = ws_mgr.attempts_root().join(&assignment.attempt_id);
    assert!(
        attempt_dir.exists(),
        "shared attempt workspace must be preserved after CleanupFailedDegraded"
    );
    assert!(
        ws_mgr.dirty_workspaces_path().exists(),
        ".worker_dirty_workspaces.json must be persisted"
    );

    server.shutdown().await;

    // Restore permissions so TempDir removes cleanly.
    let iso =
        orion_worker::workspace::derive_attempt_iso(&assignment.attempt_id).expect("derive iso");
    let locked_dir = attempt_dir.join("src/buck-out").join(iso).join("locked");
    if locked_dir.exists() {
        let _ = fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o700));
    }
}

#[tokio::test]
async fn chunker_config_enforces_hard_production_bounds() {
    let invalid_configs = [
        OutputChunkerConfig {
            max_chunk_bytes: 0,
            ..OutputChunkerConfig::default()
        },
        OutputChunkerConfig {
            max_chunk_bytes: 3, // below 4-byte UTF-8 minimum
            ..OutputChunkerConfig::default()
        },
        OutputChunkerConfig {
            max_chunk_bytes: DEFAULT_MAX_CHUNK_BYTES + 1,
            ..OutputChunkerConfig::default()
        },
        OutputChunkerConfig {
            flush_interval: Duration::ZERO,
            ..OutputChunkerConfig::default()
        },
        OutputChunkerConfig {
            flush_interval: Duration::from_millis(251),
            ..OutputChunkerConfig::default()
        },
        OutputChunkerConfig {
            max_total_bytes: 0,
            ..OutputChunkerConfig::default()
        },
        OutputChunkerConfig {
            max_total_bytes: DEFAULT_MAX_TOTAL_OUTPUT_BYTES + 1,
            ..OutputChunkerConfig::default()
        },
    ];
    for cfg in invalid_configs {
        assert!(
            cfg.validated().is_err(),
            "expected config {cfg:?} to be rejected"
        );
        assert!(OutputChunker::new(cfg).is_err());
    }

    let min_valid = OutputChunkerConfig {
        max_chunk_bytes: 4,
        flush_interval: Duration::from_millis(1),
        max_total_bytes: 4,
    };
    assert!(min_valid.validated().is_ok());
}

#[tokio::test]
async fn stalled_event_receiver_does_not_block_cancel_or_timeout() {
    let tmp = TempDir::new().expect("tempdir");
    let state_root = tmp.path().join("agent-state");
    let workdir = tmp.path().join("work");
    fs::create_dir_all(&workdir).expect("mkdir workdir");

    // Continuously writes > 8 KiB bursts so capacity-1 event channel fills immediately!
    let stub = write_stub_script(
        tmp.path(),
        "flood-sleep-buck2.sh",
        r#"#!/usr/bin/env bash
set -euo pipefail
iso="$2"
mkdir -p "buck-out/${iso}"
echo "busy" > "buck-out/${iso}/file"
echo "busy" > "${HOME}/file"
while true; do
  head -c 16384 /dev/zero | tr '\0' 'Y'
  echo ""
  sleep 0.02
done
"#,
    );

    let server = TestAgentServer::start(make_agent_config(state_root.clone(), stub)).await;
    let mut cfg = RemoteBuck2Config::new(server.base_url.clone(), 1);
    cfg.chunker_config.flush_interval = Duration::from_millis(50);
    let executor = Arc::new(RemoteBuck2Executor::new(cfg).expect("new executor"));
    executor.reconcile_startup(1).await.expect("reconcile ok");

    // Case A: Cancellation with capacity-1 receiver kept OPEN and NEVER read!
    {
        let (ev_tx, _stalled_rx) = mpsc::channel::<ExecutionEvent>(1);
        let cancel = CancellationToken::new();
        let cancel_bg = cancel.clone();
        let exec_clone = Arc::clone(&executor);
        let workdir_clone = workdir.clone();

        let task = tokio::spawn(async move {
            exec_clone
                .execute(
                    make_exec_request(
                        "att-stalled-cancel",
                        "iso-stalled-cancel",
                        workdir_clone,
                        vec!["//app:flood"],
                        REMOTE_EXEC_TEST_TIMEOUT,
                    ),
                    ev_tx,
                    cancel_bg,
                )
                .await
        });

        // Wait until the channel is definitely full and backpressured, then cancel!
        tokio::time::sleep(Duration::from_millis(150)).await;
        cancel.cancel();

        let outcome = tokio::time::timeout(Duration::from_secs(60), task)
            .await
            .expect("stalled receiver must NOT block cancellation")
            .expect("task join")
            .expect("confirmed cancel returns ExecutionOutcome");
        assert!(!outcome.success);
        assert!(outcome.cancelled);
        assert!(!outcome.timed_out);
        assert!(!workdir.join("buck-out/iso-stalled-cancel").exists());
        assert!(!state_root.join("iso-stalled-cancel").exists());
    }

    // Case B: Timeout with capacity-1 receiver kept OPEN and NEVER read!
    {
        let (ev_tx, _stalled_rx) = mpsc::channel::<ExecutionEvent>(1);
        let outcome = tokio::time::timeout(
            Duration::from_secs(60),
            executor.execute(
                make_exec_request(
                    "att-stalled-timeout",
                    "iso-stalled-timeout",
                    workdir.clone(),
                    vec!["//app:flood"],
                    Duration::from_millis(350),
                ),
                ev_tx,
                CancellationToken::new(),
            ),
        )
        .await
        .expect("stalled receiver must NOT block timeout")
        .expect("confirmed timeout returns ExecutionOutcome");
        assert!(!outcome.success);
        assert!(outcome.cancelled);
        assert!(outcome.timed_out);
        assert!(!workdir.join("buck-out/iso-stalled-timeout").exists());
        assert!(!state_root.join("iso-stalled-timeout").exists());
    }

    server.shutdown().await;
}

#[tokio::test]
async fn overlapping_reconciles_serialize_and_never_revert_newer_failure() {
    #[derive(Clone)]
    struct BarrierReconcileState {
        calls: Arc<AtomicUsize>,
        first_entered: Arc<tokio::sync::Notify>,
        release_first: Arc<tokio::sync::Notify>,
        seen_seqs: Arc<AsyncMutex<Vec<u64>>>,
    }

    async fn handle_reconcile(
        State(st): State<BarrierReconcileState>,
        Json(req): Json<ReconcileRequest>,
    ) -> Response {
        let idx = st.calls.fetch_add(1, Ordering::AcqRel) + 1;
        st.seen_seqs.lock().await.push(req.reconcile_seq);
        if idx == 1 {
            st.first_entered.notify_one();
            st.release_first.notified().await;
            return (
                StatusCode::OK,
                Json(ReconcileResponse {
                    status: "clean".to_owned(),
                    worker_boot_seq: req.worker_boot_seq,
                    session_id: req.session_id,
                    reconcile_seq: req.reconcile_seq,
                    agent_epoch: 10,
                }),
            )
                .into_response();
        }
        // Second call fails (e.g. agent degraded): must leave generation cleared (`None`)!
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(AgentErrorResponse {
                code: "DEGRADED_PRESERVED".to_owned(),
                message: "newer reconcile failed".to_owned(),
            }),
        )
            .into_response()
    }

    let st = BarrierReconcileState {
        calls: Arc::new(AtomicUsize::new(0)),
        first_entered: Arc::new(tokio::sync::Notify::new()),
        release_first: Arc::new(tokio::sync::Notify::new()),
        seen_seqs: Arc::new(AsyncMutex::new(Vec::new())),
    };
    let router = Router::new()
        .route("/v1/reconcile", post(handle_reconcile))
        .with_state(st.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let executor = Arc::new(
        RemoteBuck2Executor::new(RemoteBuck2Config::new(
            Url::parse(&format!("http://{addr}/")).expect("url"),
            1,
        ))
        .expect("new executor"),
    );

    let ex1 = Arc::clone(&executor);
    let task1 = tokio::spawn(async move { ex1.reconcile_startup(1).await });
    st.first_entered.notified().await;

    // Start overlapping reconcile 2 while reconcile 1 is still in-flight on the server.
    let ex2 = Arc::clone(&executor);
    let task2 = tokio::spawn(async move { ex2.reconcile_startup(1).await });
    tokio::time::sleep(Duration::from_millis(60)).await;

    // Because reconciliations are strictly serialized, call 2 MUST NOT have hit the server yet,
    // AND concurrent execute() MUST fail closed (no active generation while reconciling)!
    assert_eq!(st.calls.load(Ordering::Acquire), 1);
    let tmp = TempDir::new().expect("tempdir");
    let (ev_tx, _ev_rx) = mpsc::channel(4);
    let mid_exec_err = executor
        .execute(
            make_exec_request(
                "att-mid-rec",
                "iso-mid-rec",
                tmp.path().to_path_buf(),
                vec!["//app:ok"],
                Duration::from_secs(5),
            ),
            ev_tx,
            CancellationToken::new(),
        )
        .await
        .expect_err("execute during in-flight reconcile must fail closed");
    assert!(matches!(mid_exec_err, ExecError::Degraded { .. }));

    // Release call 1 (200 clean, epoch=10); call 2 then runs (seq=2) and fails (500).
    st.release_first.notify_one();
    let r1 = task1.await.expect("join1").expect("call 1 succeeds");
    assert_eq!(r1.agent_epoch, 10);
    let r2_err = task2.await.expect("join2").expect_err("call 2 fails");
    assert!(matches!(r2_err, ExecError::Degraded { .. }));

    // Final generation MUST be cleared (`None`), and sequences strictly `[1, 2]`!
    assert_eq!(executor.current_agent_epoch().await, None);
    assert_eq!(*st.seen_seqs.lock().await, vec![1, 2]);

    handle.abort();
    let _ = handle.await;
}
