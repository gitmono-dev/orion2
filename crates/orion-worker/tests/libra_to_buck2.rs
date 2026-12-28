use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use orion_contracts::{TaskSourceRef, WsMessage};
use orion_worker::config::WorkspaceBackend;
use orion_worker::coordinator::{
    CleanupStatus, ExecutorTaskRunner, FrameSink, LeaseBoundEmitter, TaskAssignment, TaskRunner,
    WorkspaceBackendRunner,
};
use orion_worker::executor::buck2_agent::{Buck2Agent, Buck2AgentConfig};
use orion_worker::executor::buck2_remote::{RemoteBuck2Config, RemoteBuck2Executor};
use orion_worker::executor::{
    BuildExecutor, ExecError, ExecutionEvent, ExecutionOutcome, ExecutionRequest,
};
use orion_worker::libra::{CancellationToken, LibraFetcher};
use orion_worker::workspace::{AttemptWorkspace, WorkspaceManager};
use orion_worker::ws::WsError;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use tokio::task::JoinHandle;
use url::Url;

const TIP_COMMIT: &str = "1111111111111111111111111111111111111111";
const MISSING_COMMIT: &str = "9999999999999999999999999999999999999999";

fn make_remote_config(base_url: Url, boot_seq: u64) -> RemoteBuck2Config {
    let mut cfg = RemoteBuck2Config::new(base_url, boot_seq);
    cfg.reconcile_timeout = Duration::from_secs(60);
    cfg.cancel_timeout = Duration::from_secs(60);
    cfg
}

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

#[derive(Default)]
struct RecordingSink {
    messages: AsyncMutex<Vec<WsMessage>>,
}

impl RecordingSink {
    async fn messages(&self) -> Vec<WsMessage> {
        self.messages.lock().await.clone()
    }
}

#[async_trait]
impl FrameSink for RecordingSink {
    async fn send_message(&self, message: WsMessage) -> Result<(), WsError> {
        self.messages.lock().await.push(message);
        Ok(())
    }
}

/// Wrapper mirroring `main.rs::PipelineExecutor`: runs `LibraFetcher` into the shared
/// `<work_root>/attempts/<attempt_id>/src` (isolating auth under `<work_root>/auth/<attempt_id>`),
/// then delegates build execution to `RemoteBuck2Executor` -> `buck2-agent`.
struct LibraToBuck2Executor {
    ws_mgr: Arc<WorkspaceManager>,
    fetcher: Arc<LibraFetcher>,
    remote: Arc<RemoteBuck2Executor>,
    sources: Arc<AsyncMutex<HashMap<String, Option<TaskSourceRef>>>>,
    buck2_invocations: Arc<AtomicUsize>,
}

#[async_trait]
impl BuildExecutor for LibraToBuck2Executor {
    async fn reconcile_startup(&self) -> Result<(), ExecError> {
        self.remote.reconcile_startup(1).await.map(|_| ())
    }

    async fn execute(
        &self,
        request: ExecutionRequest,
        event_tx: mpsc::Sender<ExecutionEvent>,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutcome, ExecError> {
        let source = self
            .sources
            .lock()
            .await
            .get(&request.attempt_id)
            .cloned()
            .flatten();
        let attempt_ws = AttemptWorkspace {
            attempt_id: request.attempt_id.clone(),
            attempt_iso: request.attempt_iso.clone(),
            attempt_dir: self.ws_mgr.attempts_root().join(&request.attempt_id),
            src_dir: request.workdir.clone(),
            auth_dir: self.ws_mgr.auth_root().join(&request.attempt_id),
        };
        self.fetcher
            .fetch_checkout(&attempt_ws, source.as_ref(), &cancel)
            .await
            .map_err(|err| ExecError::ConfirmedFailure {
                reason: format!("libra checkout failed: {err}"),
            })?;

        self.buck2_invocations.fetch_add(1, Ordering::SeqCst);
        self.remote.execute(request, event_tx, cancel).await
    }
}

fn write_executable(path: &Path, body: &str) {
    fs::write(path, body).expect("write executable script");
    let mut perms = fs::metadata(path).expect("script metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).expect("chmod +x script");
}

/// Deterministic fake `libra` binary that verifies private auth isolation, writes minimal Buck2
/// fixture files into `$PWD` (`<work_root>/attempts/<attempt_id>/src`), and supports `TIP_COMMIT`.
fn write_fake_libra(dir: &Path, log_file: &Path) -> PathBuf {
    let path = dir.join("fake-libra");
    let body = format!(
        r#"#!/usr/bin/env bash
set -euo pipefail
LOG="{log}"
printf 'CMD=%s | HOOKS=%s | HOME=%s | XDG=%s | GDB=%s | CWD=%s\n' \
  "$*" "${{LIBRA_NO_HOOKS:-}}" "${{HOME:-}}" "${{XDG_CONFIG_HOME:-}}" "${{LIBRA_CONFIG_GLOBAL_DB:-}}" "$PWD" >> "$LOG"
cmd="$1"
shift
case "$cmd" in
  init)
    mkdir -p .libra_mock
    ;;
  remote)
    printf '%s\n' "$3" > .libra_mock/remote_url
    ;;
  auth)
    IFS= read -r token || true
    mkdir -p "$HOME"
    printf '%s\n' "$token" > "$HOME/.token_received"
    ;;
  fetch)
    printf '%s\n' "{tip}" > .libra_mock/commits
    ;;
  rev-parse)
    spec="$2"
    if [ "$spec" = "HEAD" ]; then
      cat .libra_mock/HEAD
      exit 0
    fi
    # As in Libra and Git, only `<id>^{{commit}}` requires the object; a bare ID is echoed back.
    commit="${{spec%'^{{commit}}'}}"
    if [ "$commit" = "$spec" ] || {{ [ -f .libra_mock/commits ] && grep -Fxq "$commit" .libra_mock/commits; }}; then
      printf '%s\n' "$commit"
      exit 0
    fi
    exit 128
    ;;
  switch)
    sha="$2"
    if [ -f .libra_mock/commits ] && grep -Fxq "$sha" .libra_mock/commits; then
      printf '%s\n' "$sha" > .libra_mock/HEAD
      mkdir -p smoke
      printf '[repositories]\nroot = .\n' > .buckconfig
      printf 'ok_marker=%s\n' "$sha" > smoke/BUCK
      exit 0
    fi
    echo "commit not found" >&2
    exit 128
    ;;
  *)
    echo "unsupported libra command: $cmd" >&2
    exit 2
    ;;
esac
"#,
        log = log_file.display(),
        tip = TIP_COMMIT,
    );
    write_executable(&path, &body);
    path
}

/// Stub `buck2` script that verifies:
/// 1. Checked-out files exist in `$PWD` (`<work_root>/attempts/<attempt_id>/src`).
/// 2. `<work_root>/auth/<attempt_id>` does NOT exist when `buck2` starts and no auth path/token
///    leaked into `buck2`'s environment.
/// 3. Populates both `buck-out/<iso>` and `<state_root>/<iso>` so Stage 1 cleanup by `buck2-agent`
///    is genuinely exercised.
fn write_stub_buck2(
    dir: &Path,
    auth_root: &Path,
    state_root: &Path,
    buck2_log: &Path,
    make_buck_out_undeletable: bool,
) -> PathBuf {
    let path = dir.join("stub-buck2");
    let lock_snippet = if make_buck_out_undeletable {
        r#"chmod 0500 "$PWD/buck-out/$ISO/art" "$PWD/buck-out/$ISO""#
    } else {
        ""
    };
    let body = format!(
        r#"#!/usr/bin/env bash
set -euo pipefail
LOG="{log}"
AUTH_ROOT="{auth_root}"
STATE_ROOT="{state_root}"

# Extract --isolation-dir <iso>
ISO=""
args=("$@")
for ((i=0; i<${{#args[@]}}; i++)); do
  if [ "${{args[$i]}}" = "--isolation-dir" ] && [ $((i+1)) -lt ${{#args[@]}} ]; then
    ISO="${{args[$((i+1))]}}"
  fi
done

if [ -z "$ISO" ]; then
  echo "missing --isolation-dir" >&2
  exit 1
fi

# Verify checked-out fixture exists in shared attempts/<id>/src
if [ ! -f "$PWD/.buckconfig" ] || [ ! -f "$PWD/smoke/BUCK" ]; then
  echo "checked-out source files missing in $PWD" >&2
  exit 1
fi

# Verify private auth directory is NOT exposed to buck2 and already cleaned for this attempt
if [ -d "$AUTH_ROOT/$ISO" ]; then
  echo "ERROR: private auth dir $AUTH_ROOT/$ISO leaked into buck2 phase" >&2
  exit 1
fi
case "${{HOME:-}}" in
  "$AUTH_ROOT"*)
    echo "ERROR: HOME leaked auth_root into buck2: ${{HOME:-}}" >&2
    exit 1
    ;;
esac

mkdir -p "$PWD/buck-out/$ISO/art" "$STATE_ROOT/$ISO/daemon"
printf 'artifact-ok\n' > "$PWD/buck-out/$ISO/art/ok.txt"
printf 'state-ok\n' > "$STATE_ROOT/$ISO/daemon/state.txt"
{lock_snippet}

printf 'CWD=%s ISO=%s ARGS=%s\n' "$PWD" "$ISO" "$*" >> "$LOG"
echo "BUILD SUCCEEDED for //smoke:ok (iso=$ISO)"
exit 0
"#,
        log = buck2_log.display(),
        auth_root = auth_root.display(),
        state_root = state_root.display(),
        lock_snippet = lock_snippet,
    );
    write_executable(&path, &body);
    path
}

fn write_token_file(dir: &Path) -> PathBuf {
    let token_path = dir.join("mega2.token");
    fs::write(&token_path, "wk35-secret-libra-token\n").expect("write token file");
    let mut perms = fs::metadata(&token_path).expect("token meta").permissions();
    perms.set_mode(0o600);
    fs::set_permissions(&token_path, perms).expect("chmod 0600 token");
    token_path
}

fn make_agent_config(state_root: PathBuf, buck2_bin: PathBuf) -> Buck2AgentConfig {
    let mut cfg = Buck2AgentConfig::new(state_root);
    cfg.buck2_bin = buck2_bin;
    cfg.cancel_sigterm_grace = Duration::from_millis(250);
    cfg.cancel_total_timeout = Duration::from_secs(5);
    cfg.reconcile_drain_timeout = Duration::from_secs(10);
    cfg
}

fn non_control_auth_entries(auth_root: &Path) -> Vec<String> {
    let allowed = [
        ".boot_epoch",
        ".boot_epoch.lock",
        ".worker_instance.lock",
        ".worker_recovery.lock",
    ];
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(auth_root) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !allowed.contains(&name.as_str()) {
                out.push(name);
            }
        }
    }
    out
}

#[tokio::test]
async fn libra_checkout_to_shared_attempts_and_buck2_agent_two_stage_non_overlapping_cleanup() {
    let temp = TempDir::new().expect("tempdir");
    let work_root = temp.path().join("work");
    let cache_root = temp.path().join("cache");
    let state_root = temp.path().join("buck2-state");
    let bin_dir = temp.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("mkdir bin");

    let ws_mgr = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::Libra)
            .expect("init WorkspaceManager"),
    );

    let libra_log = temp.path().join("libra.log");
    let buck2_log = temp.path().join("buck2.log");
    let fake_libra = write_fake_libra(&bin_dir, &libra_log);
    let stub_buck2 = write_stub_buck2(
        &bin_dir,
        &ws_mgr.auth_root(),
        &state_root,
        &buck2_log,
        false,
    );
    let token_file = write_token_file(temp.path());

    let agent_srv = TestAgentServer::start(make_agent_config(state_root.clone(), stub_buck2)).await;
    let remote = RemoteBuck2Executor::new(make_remote_config(agent_srv.base_url.clone(), 1))
        .expect("create RemoteBuck2Executor");
    remote
        .reconcile_startup(1)
        .await
        .expect("reconcile startup");

    let fetcher = LibraFetcher::new(
        Url::parse("http://mega2.internal:8000").expect("valid mega2 url"),
        Some("ci-bot".to_owned()),
        Some(token_file),
    )
    .expect("create LibraFetcher")
    .with_libra_bin(fake_libra);

    let attempt_id = "att-wk35-stage-1";
    let attempt_ws = ws_mgr
        .prepare_attempt(attempt_id)
        .expect("prepare shared attempt dir");
    assert_eq!(
        attempt_ws.attempt_dir,
        work_root.join("attempts").join(attempt_id)
    );
    assert_eq!(attempt_ws.src_dir, attempt_ws.attempt_dir.join("src"));
    assert_eq!(attempt_ws.auth_dir, work_root.join("auth").join(attempt_id));

    let source = TaskSourceRef {
        repo_path: "/project".to_owned(),
        commit_sha: TIP_COMMIT.to_owned(),
        cl_link: None,
        ref_name: Some("main".to_owned()),
        head_revision: None,
    };
    let cancel = CancellationToken::new();
    let checkout = fetcher
        .fetch_checkout(&attempt_ws, Some(&source), &cancel)
        .await
        .expect("libra checkout succeeds");
    assert_eq!(checkout.commit_sha, TIP_COMMIT);
    assert!(
        attempt_ws.src_dir.join("smoke/BUCK").is_file(),
        "checked-out repo must reside in shared attempts/<id>/src"
    );
    assert!(
        !attempt_ws.auth_dir.exists(),
        "private auth_dir must be removed immediately after libra checkout before buck2 runs"
    );

    // Execute through RemoteBuck2Executor -> Buck2Agent on the shared src_dir
    let (event_tx, mut event_rx) = mpsc::channel(64);
    let req = ExecutionRequest {
        operation: Default::default(),
        compile_scope: None,
        attempt_id: attempt_id.to_owned(),
        attempt_iso: attempt_ws.attempt_iso.clone(),
        workdir: attempt_ws.src_dir.clone(),
        targets: vec!["//smoke:ok".to_owned()],
        timeout: Duration::from_secs(30),
    };
    let outcome = remote
        .execute(req, event_tx, cancel)
        .await
        .expect("remote buck2 execution succeeds");
    assert!(outcome.success);
    assert_eq!(outcome.exit_code, Some(0));

    let mut combined_output = String::new();
    while let Ok(ev) = event_rx.try_recv() {
        if let ExecutionEvent::OutputChunk(text) = ev {
            combined_output.push_str(&text);
        }
    }
    assert!(
        combined_output.contains("BUILD SUCCEEDED"),
        "expected build output, got: {combined_output}"
    );

    // Stage 1 invariant (non-overlapping cleanup):
    // buck2-agent MUST have removed buck-out/<iso> and <state_root>/<iso>,
    // while leaving <work_root>/attempts/<attempt_id>/src intact for Stage 2!
    assert!(
        !attempt_ws
            .src_dir
            .join("buck-out")
            .join(&attempt_ws.attempt_iso)
            .exists(),
        "Stage 1: buck2-agent must delete buck-out/<attempt_iso>"
    );
    assert!(
        !state_root.join(&attempt_ws.attempt_iso).exists(),
        "Stage 1: buck2-agent must delete <state_root>/<attempt_iso>"
    );
    assert!(
        attempt_ws.src_dir.join("smoke/BUCK").is_file(),
        "Stage 1 must NOT delete shared attempts/<attempt_id>/src (WorkspaceManager owns Stage 2)"
    );

    // Stage 2: WorkspaceManager removes <work_root>/attempts/<attempt_id> and <work_root>/auth/<attempt_id>
    ws_mgr
        .cleanup_attempt(attempt_id, true)
        .expect("Stage 2 cleanup succeeds");
    assert!(
        !attempt_ws.attempt_dir.exists(),
        "Stage 2: WorkspaceManager must remove <work_root>/attempts/<attempt_id>"
    );
    assert!(
        !attempt_ws.auth_dir.exists(),
        "Stage 2: <work_root>/auth/<attempt_id> must not exist"
    );
    assert_eq!(
        fs::read_dir(ws_mgr.attempts_root())
            .expect("read attempts root")
            .count(),
        0,
        "shared attempts root must be empty after Stage 2"
    );
    assert!(
        non_control_auth_entries(&ws_mgr.auth_root()).is_empty(),
        "private auth root must have zero attempt subdirs or dirty markers"
    );

    // Verify libra used isolated auth_dir under work_root/auth/<attempt_id>
    let libra_log_text = fs::read_to_string(&libra_log).expect("read libra log");
    assert!(
        libra_log_text.contains(&attempt_ws.auth_dir.display().to_string()),
        "libra must run with HOME/XDG/GDB inside private auth_dir"
    );
    let buck2_log_text = fs::read_to_string(&buck2_log).expect("read buck2 log");
    assert!(
        buck2_log_text.contains(&attempt_ws.src_dir.display().to_string()),
        "buck2 must execute inside shared attempts/<attempt_id>/src"
    );

    agent_srv.shutdown().await;
}

#[tokio::test]
async fn libra_to_buck2_via_executor_task_runner_end_to_end_cleans_all_three_roots() {
    let temp = TempDir::new().expect("tempdir");
    let work_root = temp.path().join("work");
    let cache_root = temp.path().join("cache");
    let state_root = temp.path().join("buck2-state");
    let bin_dir = temp.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("mkdir bin");

    let ws_mgr = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::Libra)
            .expect("init WorkspaceManager"),
    );
    let libra_log = temp.path().join("libra.log");
    let buck2_log = temp.path().join("buck2.log");
    let fake_libra = write_fake_libra(&bin_dir, &libra_log);
    let stub_buck2 = write_stub_buck2(
        &bin_dir,
        &ws_mgr.auth_root(),
        &state_root,
        &buck2_log,
        false,
    );

    let agent_srv = TestAgentServer::start(make_agent_config(state_root.clone(), stub_buck2)).await;
    let remote = Arc::new(
        RemoteBuck2Executor::new(make_remote_config(agent_srv.base_url.clone(), 1))
            .expect("create RemoteBuck2Executor"),
    );
    remote
        .reconcile_startup(1)
        .await
        .expect("reconcile startup");

    let fetcher = Arc::new(
        LibraFetcher::new(
            Url::parse("http://mega2.internal:8000").expect("valid mega2 url"),
            None,
            None,
        )
        .expect("create LibraFetcher")
        .with_libra_bin(fake_libra),
    );

    let attempt_id = "att-wk35-runner-1";
    let sources = Arc::new(AsyncMutex::new(HashMap::from([(
        attempt_id.to_owned(),
        Some(TaskSourceRef {
            repo_path: "/project".to_owned(),
            commit_sha: TIP_COMMIT.to_owned(),
            cl_link: None,
            ref_name: Some("main".to_owned()),
            head_revision: None,
        }),
    )])));
    let invocations = Arc::new(AtomicUsize::new(0));
    let pipeline = Arc::new(LibraToBuck2Executor {
        ws_mgr: Arc::clone(&ws_mgr),
        fetcher,
        remote,
        sources,
        buck2_invocations: Arc::clone(&invocations),
    });

    let runner = ExecutorTaskRunner::new(
        pipeline,
        WorkspaceBackendRunner::local(Arc::clone(&ws_mgr)),
        Duration::from_secs(30),
    );

    let assignment = TaskAssignment {
        operation: Default::default(),
        worker_id: "worker-wk35-runner".to_owned(),
        environment_id: "env-wk35-1".to_owned(),
        task_id: "task-wk35-1".to_owned(),
        attempt_id: attempt_id.to_owned(),
        lease_id: "lease-wk35-1".to_owned(),
        targets: vec!["//smoke:ok".to_owned()],
        source: Some(TaskSourceRef {
            repo_path: "/project".to_owned(),
            commit_sha: TIP_COMMIT.to_owned(),
            cl_link: None,
            ref_name: Some("main".to_owned()),
            head_revision: None,
        }),
    };
    let sink = Arc::new(RecordingSink::default());
    let emitter = LeaseBoundEmitter::new(
        &assignment,
        Arc::clone(&sink) as Arc<dyn FrameSink>,
        Arc::new(AtomicBool::new(false)),
    );
    let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(None);

    let outcome = runner.run(assignment.clone(), emitter, cancel_rx).await;
    assert!(outcome.success, "expected TaskExecutionOutcome.success");
    assert_eq!(outcome.exit_code, Some(0));
    assert_eq!(invocations.load(Ordering::SeqCst), 1);

    let cleanup_status = runner.cleanup(&assignment, None).await;
    assert_eq!(cleanup_status, CleanupStatus::Clean);

    let msgs = sink.messages().await;
    assert!(
        msgs.iter().any(
            |m| matches!(m, WsMessage::Output { chunk, .. } if chunk.contains("BUILD SUCCEEDED"))
        ),
        "expected Output frame with BUILD SUCCEEDED"
    );

    assert!(
        !state_root.join(attempt_id).exists(),
        "buck2 state root must not retain attempt dir"
    );
    assert_eq!(
        fs::read_dir(ws_mgr.attempts_root())
            .expect("read attempts root")
            .count(),
        0,
        "shared attempts root must be empty"
    );
    assert!(
        non_control_auth_entries(&ws_mgr.auth_root()).is_empty(),
        "private auth root must have zero attempt subdirs or dirty markers"
    );

    agent_srv.shutdown().await;
}

#[tokio::test]
async fn libra_to_buck2_cleanup_failure_degrades_and_preserves_shared_attempt_dir() {
    let temp = TempDir::new().expect("tempdir");
    let work_root = temp.path().join("work");
    let cache_root = temp.path().join("cache");
    let state_root = temp.path().join("buck2-state");
    let bin_dir = temp.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("mkdir bin");

    let ws_mgr = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::Libra)
            .expect("init WorkspaceManager"),
    );
    let libra_log = temp.path().join("libra.log");
    let buck2_log = temp.path().join("buck2.log");
    let fake_libra = write_fake_libra(&bin_dir, &libra_log);
    // Stub makes buck-out/<iso> undeletable (0500) so Stage 1 cleanup fails -> CleanupFailedDegraded
    let stub_buck2 = write_stub_buck2(&bin_dir, &ws_mgr.auth_root(), &state_root, &buck2_log, true);

    let agent_srv = TestAgentServer::start(make_agent_config(state_root.clone(), stub_buck2)).await;
    let remote = Arc::new(
        RemoteBuck2Executor::new(make_remote_config(agent_srv.base_url.clone(), 1))
            .expect("create RemoteBuck2Executor"),
    );
    remote
        .reconcile_startup(1)
        .await
        .expect("reconcile startup");

    let fetcher = Arc::new(
        LibraFetcher::new(
            Url::parse("http://mega2.internal:8000").expect("valid mega2 url"),
            None,
            None,
        )
        .expect("create LibraFetcher")
        .with_libra_bin(fake_libra),
    );

    let attempt_id = "att-wk35-degrade-1";
    let sources = Arc::new(AsyncMutex::new(HashMap::from([(
        attempt_id.to_owned(),
        Some(TaskSourceRef {
            repo_path: "/project".to_owned(),
            commit_sha: TIP_COMMIT.to_owned(),
            cl_link: None,
            ref_name: Some("main".to_owned()),
            head_revision: None,
        }),
    )])));
    let invocations = Arc::new(AtomicUsize::new(0));
    let pipeline = Arc::new(LibraToBuck2Executor {
        ws_mgr: Arc::clone(&ws_mgr),
        fetcher,
        remote,
        sources,
        buck2_invocations: invocations,
    });

    let runner = ExecutorTaskRunner::new(
        pipeline,
        WorkspaceBackendRunner::local(Arc::clone(&ws_mgr)),
        Duration::from_secs(30),
    );

    let assignment = TaskAssignment {
        operation: Default::default(),
        worker_id: "worker-wk35-degrade".to_owned(),
        environment_id: "env-wk35-1".to_owned(),
        task_id: "task-wk35-degrade".to_owned(),
        attempt_id: attempt_id.to_owned(),
        lease_id: "lease-wk35-degrade".to_owned(),
        targets: vec!["//smoke:ok".to_owned()],
        source: Some(TaskSourceRef {
            repo_path: "/project".to_owned(),
            commit_sha: TIP_COMMIT.to_owned(),
            cl_link: None,
            ref_name: Some("main".to_owned()),
            head_revision: None,
        }),
    };
    let sink = Arc::new(RecordingSink::default());
    let emitter = LeaseBoundEmitter::new(
        &assignment,
        Arc::clone(&sink) as Arc<dyn FrameSink>,
        Arc::new(AtomicBool::new(false)),
    );
    let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(None);

    let outcome = runner.run(assignment.clone(), emitter, cancel_rx).await;
    assert!(
        !outcome.success,
        "CleanupFailedDegraded must never report outcome.success == true"
    );
    assert_eq!(outcome.exit_code, None);

    let cleanup_status = runner.cleanup(&assignment, None).await;
    assert!(
        matches!(cleanup_status, CleanupStatus::FailedDegraded { .. }),
        "expected FailedDegraded when Stage 1 cleanup fails, got {cleanup_status:?}"
    );

    // Both markers must be persisted and shared attempts/<attempt_id> preserved
    assert!(
        state_root.join(".agent_degraded.json").is_file(),
        "buck2-agent must persist .agent_degraded.json"
    );
    assert!(
        ws_mgr.dirty_workspaces_path().is_file(),
        "WorkspaceManager must persist .worker_dirty_workspaces.json"
    );
    let preserved_attempt_dir = ws_mgr.attempts_root().join(attempt_id);
    assert!(
        preserved_attempt_dir.exists(),
        "shared attempts/<attempt_id> must be preserved when Stage 1 cleanup fails"
    );

    // Restore permissions so TempDir cleanup succeeds cleanly
    let buck_out = preserved_attempt_dir.join("src").join("buck-out");
    if let Ok(entries) = fs::read_dir(&buck_out) {
        for entry in entries.flatten() {
            let iso_dir = entry.path();
            let _ = fs::set_permissions(&iso_dir, fs::Permissions::from_mode(0o755));
            let _ = fs::set_permissions(iso_dir.join("art"), fs::Permissions::from_mode(0o755));
        }
    }

    agent_srv.shutdown().await;
}

#[tokio::test]
async fn libra_to_buck2_checkout_failure_cleans_auth_and_attempt_without_invoking_buck2() {
    let temp = TempDir::new().expect("tempdir");
    let work_root = temp.path().join("work");
    let cache_root = temp.path().join("cache");
    let state_root = temp.path().join("buck2-state");
    let bin_dir = temp.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("mkdir bin");

    let ws_mgr = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::Libra)
            .expect("init WorkspaceManager"),
    );
    let libra_log = temp.path().join("libra.log");
    let buck2_log = temp.path().join("buck2.log");
    let fake_libra = write_fake_libra(&bin_dir, &libra_log);
    let stub_buck2 = write_stub_buck2(
        &bin_dir,
        &ws_mgr.auth_root(),
        &state_root,
        &buck2_log,
        false,
    );
    let token_file = write_token_file(temp.path());

    let agent_srv = TestAgentServer::start(make_agent_config(state_root.clone(), stub_buck2)).await;
    let remote = Arc::new(
        RemoteBuck2Executor::new(make_remote_config(agent_srv.base_url.clone(), 1))
            .expect("create RemoteBuck2Executor"),
    );
    remote
        .reconcile_startup(1)
        .await
        .expect("reconcile startup");

    let fetcher = Arc::new(
        LibraFetcher::new(
            Url::parse("http://mega2.internal:8000").expect("valid mega2 url"),
            Some("ci-bot".to_owned()),
            Some(token_file),
        )
        .expect("create LibraFetcher")
        .with_libra_bin(fake_libra),
    );

    let attempt_id = "att-wk35-missing-1";
    let sources = Arc::new(AsyncMutex::new(HashMap::from([(
        attempt_id.to_owned(),
        Some(TaskSourceRef {
            repo_path: "/project".to_owned(),
            commit_sha: MISSING_COMMIT.to_owned(),
            cl_link: None,
            ref_name: Some("main".to_owned()),
            head_revision: None,
        }),
    )])));
    let invocations = Arc::new(AtomicUsize::new(0));
    let pipeline = Arc::new(LibraToBuck2Executor {
        ws_mgr: Arc::clone(&ws_mgr),
        fetcher,
        remote,
        sources,
        buck2_invocations: Arc::clone(&invocations),
    });

    let runner = ExecutorTaskRunner::new(
        pipeline,
        WorkspaceBackendRunner::local(Arc::clone(&ws_mgr)),
        Duration::from_secs(30),
    );

    let assignment = TaskAssignment {
        operation: Default::default(),
        worker_id: "worker-wk35-fail".to_owned(),
        environment_id: "env-wk35-1".to_owned(),
        task_id: "task-wk35-missing".to_owned(),
        attempt_id: attempt_id.to_owned(),
        lease_id: "lease-wk35-missing".to_owned(),
        targets: vec!["//smoke:ok".to_owned()],
        source: Some(TaskSourceRef {
            repo_path: "/project".to_owned(),
            commit_sha: MISSING_COMMIT.to_owned(),
            cl_link: None,
            ref_name: Some("main".to_owned()),
            head_revision: None,
        }),
    };
    let sink = Arc::new(RecordingSink::default());
    let emitter = LeaseBoundEmitter::new(
        &assignment,
        Arc::clone(&sink) as Arc<dyn FrameSink>,
        Arc::new(AtomicBool::new(false)),
    );
    let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(None);

    let outcome = runner.run(assignment.clone(), emitter, cancel_rx).await;
    assert!(!outcome.success, "missing commit checkout must fail");
    assert_eq!(
        invocations.load(Ordering::SeqCst),
        0,
        "buck2 must NOT be invoked when libra checkout fails"
    );

    let cleanup_status = runner.cleanup(&assignment, None).await;
    assert_eq!(cleanup_status, CleanupStatus::Clean);

    assert_eq!(
        fs::read_dir(ws_mgr.attempts_root())
            .expect("read attempts root")
            .count(),
        0,
        "shared attempts root must be cleaned after checkout failure"
    );
    assert!(
        non_control_auth_entries(&ws_mgr.auth_root()).is_empty(),
        "private auth root must have zero attempt subdirs after checkout failure"
    );

    agent_srv.shutdown().await;
}

#[tokio::test]
async fn libra_to_buck2_derives_refs_cl_when_ref_name_omitted() {
    let temp = TempDir::new().expect("tempdir");
    let work_root = temp.path().join("work");
    let cache_root = temp.path().join("cache");
    let state_root = temp.path().join("buck2-state");
    let bin_dir = temp.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("mkdir bin");

    let ws_mgr = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::Libra)
            .expect("init WorkspaceManager"),
    );
    let libra_log = temp.path().join("libra.log");
    let buck2_log = temp.path().join("buck2.log");
    let fake_libra = write_fake_libra(&bin_dir, &libra_log);
    let stub_buck2 = write_stub_buck2(
        &bin_dir,
        &ws_mgr.auth_root(),
        &state_root,
        &buck2_log,
        false,
    );

    let agent_srv = TestAgentServer::start(make_agent_config(state_root.clone(), stub_buck2)).await;
    let remote = Arc::new(
        RemoteBuck2Executor::new(make_remote_config(agent_srv.base_url.clone(), 1))
            .expect("create RemoteBuck2Executor"),
    );
    remote
        .reconcile_startup(1)
        .await
        .expect("reconcile startup");

    let fetcher = Arc::new(
        LibraFetcher::new(
            Url::parse("http://mega2.internal:8000").expect("valid mega2 url"),
            None,
            None,
        )
        .expect("create LibraFetcher")
        .with_libra_bin(fake_libra),
    );

    let attempt_id = "att-clb09-derived-1";
    let cl_source = TaskSourceRef {
        repo_path: "/project".to_owned(),
        commit_sha: TIP_COMMIT.to_owned(),
        cl_link: Some("CL-DERIVED-99".to_owned()),
        ref_name: None,
        head_revision: Some(1),
    };
    let sources = Arc::new(AsyncMutex::new(HashMap::from([(
        attempt_id.to_owned(),
        Some(cl_source.clone()),
    )])));
    let invocations = Arc::new(AtomicUsize::new(0));
    let pipeline = Arc::new(LibraToBuck2Executor {
        ws_mgr: Arc::clone(&ws_mgr),
        fetcher,
        remote,
        sources,
        buck2_invocations: Arc::clone(&invocations),
    });

    let runner = ExecutorTaskRunner::new(
        pipeline,
        WorkspaceBackendRunner::local(Arc::clone(&ws_mgr)),
        Duration::from_secs(30),
    );

    let assignment = TaskAssignment {
        operation: Default::default(),
        worker_id: "worker-clb09-derived".to_owned(),
        environment_id: "env-clb09-1".to_owned(),
        task_id: "task-clb09-derived".to_owned(),
        attempt_id: attempt_id.to_owned(),
        lease_id: "lease-clb09-derived".to_owned(),
        targets: vec!["//smoke:ok".to_owned()],
        source: Some(cl_source),
    };
    let sink = Arc::new(RecordingSink::default());
    let emitter = LeaseBoundEmitter::new(
        &assignment,
        Arc::clone(&sink) as Arc<dyn FrameSink>,
        Arc::new(AtomicBool::new(false)),
    );
    let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(None);

    let outcome = runner.run(assignment.clone(), emitter, cancel_rx).await;
    assert!(
        outcome.success,
        "derived refs/cl checkout + build must succeed"
    );
    assert_eq!(invocations.load(Ordering::SeqCst), 1);

    let log = fs::read_to_string(&libra_log).expect("read libra log");
    assert!(
        log.contains(
            "CMD=fetch origin +refs/cl/CL-DERIVED-99:refs/remotes/origin/cl/CL-DERIVED-99 --depth 1"
        ),
        "expected derived explicit refs/cl refspec in libra invocation log, got:\n{log}"
    );

    let cleanup_status = runner.cleanup(&assignment, None).await;
    assert_eq!(cleanup_status, CleanupStatus::Clean);
    agent_srv.shutdown().await;
}

fn run_git_checked(cwd: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "clb09-test")
        .env("GIT_AUTHOR_EMAIL", "clb09@example.invalid")
        .env("GIT_COMMITTER_NAME", "clb09-test")
        .env("GIT_COMMITTER_EMAIL", "clb09@example.invalid")
        .output()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git {:?} failed (status={:?})\nstdout: {}\nstderr: {}",
        args,
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

struct LocalGitHttpServer {
    base_url: Url,
    handle: JoinHandle<()>,
}

impl LocalGitHttpServer {
    async fn start(project_root: PathBuf) -> Self {
        let exec_path_out = std::process::Command::new("git")
            .arg("--exec-path")
            .output()
            .expect("git --exec-path");
        assert!(exec_path_out.status.success(), "git --exec-path failed");
        let exec_path = String::from_utf8_lossy(&exec_path_out.stdout)
            .trim()
            .to_owned();
        let backend_bin = Arc::new(PathBuf::from(exec_path).join("git-http-backend"));
        assert!(
            backend_bin.is_file(),
            "git-http-backend missing at {}",
            backend_bin.display()
        );
        let root = Arc::new(project_root);

        let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
            let backend_bin = Arc::clone(&backend_bin);
            let root = Arc::clone(&root);
            async move {
                let method = req.method().as_str().to_owned();
                let path_info = req.uri().path().to_owned();
                let query = req.uri().query().unwrap_or("").to_owned();
                let content_type = req
                    .headers()
                    .get(http::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                let body = axum::body::to_bytes(req.into_body(), 4 * 1024 * 1024)
                    .await
                    .unwrap_or_default();

                let mut cmd = tokio::process::Command::new(backend_bin.as_ref());
                cmd.env("GIT_PROJECT_ROOT", root.as_ref())
                    .env("GIT_HTTP_EXPORT_ALL", "1")
                    .env("PATH_INFO", &path_info)
                    .env("QUERY_STRING", &query)
                    .env("REQUEST_METHOD", &method)
                    .env("CONTENT_TYPE", &content_type)
                    .env("CONTENT_LENGTH", body.len().to_string())
                    .env("REMOTE_ADDR", "127.0.0.1")
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped());

                let mut child = cmd.spawn().expect("spawn git-http-backend");
                if let Some(mut stdin) = child.stdin.take() {
                    use tokio::io::AsyncWriteExt;
                    let _ = stdin.write_all(&body).await;
                    let _ = stdin.shutdown().await;
                }
                let out = child
                    .wait_with_output()
                    .await
                    .expect("wait git-http-backend");
                let raw = out.stdout;
                let (hdr_bytes, body_bytes) =
                    if let Some(idx) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        (&raw[..idx], &raw[idx + 4..])
                    } else if let Some(idx) = raw.windows(2).position(|w| w == b"\n\n") {
                        (&raw[..idx], &raw[idx + 2..])
                    } else {
                        (&[][..], &raw[..])
                    };

                let mut status = http::StatusCode::OK;
                let mut builder = http::Response::builder();
                for line in String::from_utf8_lossy(hdr_bytes).lines() {
                    if let Some((k, v)) = line.split_once(':') {
                        let key = k.trim();
                        let val = v.trim();
                        if key.eq_ignore_ascii_case("status") {
                            if let Some(code_str) = val.split_whitespace().next()
                                && let Ok(code) = code_str.parse::<u16>()
                                && let Ok(sc) = http::StatusCode::from_u16(code)
                            {
                                status = sc;
                            }
                        } else {
                            builder = builder.header(key, val);
                        }
                    }
                }
                builder
                    .status(status)
                    .body(axum::body::Body::from(body_bytes.to_vec()))
                    .expect("build cgi response")
            }
        });

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind git http listener");
        let addr = listener.local_addr().expect("git http local_addr");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let base_url = Url::parse(&format!("http://{addr}")).expect("valid git http url");
        Self { base_url, handle }
    }

    async fn shutdown(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

/// Real `libra` CLI E2E regression test for unmerged commits reachable ONLY via `refs/cl/<link>`
/// (not on `main`):
/// 1. Explicit `ref_name = Some("refs/cl/CL-E2E-42")` at tip commit (Stage 1 shallow fetch).
/// 2. Omitted `ref_name = None` with `cl_link = Some("CL-E2E-42")` (safe derived `refs/cl/<link>`).
/// 3. Older unmerged CL commit behind the tip of `refs/cl/CL-E2E-42` (Stage 2 full-fetch fallback
///    after Stage 1 shallow fetch).
#[tokio::test]
#[ignore = "requires real libra and git-http-backend binaries"]
async fn real_libra_fetches_unmerged_refs_cl_commits_and_runs_buck2() {
    let temp = TempDir::new().expect("tempdir");
    let git_root = temp.path().join("git-root");
    let bare = git_root.join("project.git");
    let seed = temp.path().join("seed");
    fs::create_dir_all(&bare).expect("mkdir bare");
    fs::create_dir_all(&seed).expect("mkdir seed");

    run_git_checked(&bare, &["init", "--bare", "."]);
    run_git_checked(&bare, &["config", "http.uploadpack", "true"]);
    run_git_checked(&bare, &["config", "protocol.version", "0"]);

    run_git_checked(&seed, &["init", "."]);
    fs::write(seed.join(".buckconfig"), "[repositories]\nroot = .\n").expect("write .buckconfig");
    run_git_checked(&seed, &["add", "."]);
    run_git_checked(&seed, &["commit", "-m", "main base commit"]);
    run_git_checked(&seed, &["branch", "-M", "main"]);
    run_git_checked(
        &seed,
        &["remote", "add", "origin", bare.to_str().expect("bare utf8")],
    );
    run_git_checked(&seed, &["push", "origin", "main"]);
    let main_sha = run_git_checked(&seed, &["rev-parse", "HEAD"]);

    // Create two unmerged commits pushed ONLY to refs/cl/CL-E2E-42 (not reachable from main).
    run_git_checked(&seed, &["checkout", "-b", "cl-topic"]);
    fs::create_dir_all(seed.join("smoke")).expect("mkdir smoke");
    fs::write(seed.join("smoke/BUCK"), "cl_marker = 'unmerged-cl-v1'\n").expect("write v1 BUCK");
    run_git_checked(&seed, &["add", "."]);
    run_git_checked(&seed, &["commit", "-m", "unmerged cl commit v1"]);
    let cl_older_sha = run_git_checked(&seed, &["rev-parse", "HEAD"]);

    fs::write(seed.join("smoke/BUCK"), "cl_marker = 'unmerged-cl-v2'\n").expect("write v2 BUCK");
    run_git_checked(&seed, &["add", "."]);
    run_git_checked(&seed, &["commit", "-m", "unmerged cl commit v2"]);
    let cl_tip_sha = run_git_checked(&seed, &["rev-parse", "HEAD"]);

    run_git_checked(&seed, &["push", "origin", "HEAD:refs/cl/CL-E2E-42"]);
    assert_ne!(cl_older_sha, main_sha);
    assert_ne!(cl_tip_sha, cl_older_sha);

    let git_http = LocalGitHttpServer::start(git_root).await;

    let work_root = temp.path().join("work");
    let cache_root = temp.path().join("cache");
    let state_root = temp.path().join("buck2-state");
    let bin_dir = temp.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("mkdir bin");

    let ws_mgr = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::Libra)
            .expect("init WorkspaceManager"),
    );
    let buck2_log = temp.path().join("buck2.log");
    let stub_buck2 = write_stub_buck2(
        &bin_dir,
        &ws_mgr.auth_root(),
        &state_root,
        &buck2_log,
        false,
    );
    let agent_srv = TestAgentServer::start(make_agent_config(state_root.clone(), stub_buck2)).await;
    let remote = Arc::new(
        RemoteBuck2Executor::new(make_remote_config(agent_srv.base_url.clone(), 1))
            .expect("create RemoteBuck2Executor"),
    );
    remote
        .reconcile_startup(1)
        .await
        .expect("reconcile startup");

    // Use real `libra` binary from PATH (default in LibraFetcher::new).
    let fetcher =
        Arc::new(LibraFetcher::new(git_http.base_url.clone(), None, None).expect("LibraFetcher"));

    // Case 1 & 2 & 3: verify checkout metadata directly AND full ExecutorTaskRunner -> Buck2Agent.
    let cases = [
        (
            "att-clb09-real-explicit",
            TaskSourceRef {
                repo_path: "/project.git".to_owned(),
                commit_sha: cl_tip_sha.clone(),
                cl_link: Some("CL-E2E-42".to_owned()),
                ref_name: Some("refs/cl/CL-E2E-42".to_owned()),
                head_revision: Some(2),
            },
            false,
            "cl_marker = 'unmerged-cl-v2'\n",
        ),
        (
            "att-clb09-real-derived",
            TaskSourceRef {
                repo_path: "/project.git".to_owned(),
                commit_sha: cl_tip_sha.clone(),
                cl_link: Some("CL-E2E-42".to_owned()),
                ref_name: None,
                head_revision: Some(2),
            },
            false,
            "cl_marker = 'unmerged-cl-v2'\n",
        ),
        (
            "att-clb09-real-older",
            TaskSourceRef {
                repo_path: "/project.git".to_owned(),
                commit_sha: cl_older_sha.clone(),
                cl_link: Some("CL-E2E-42".to_owned()),
                ref_name: Some("refs/cl/CL-E2E-42".to_owned()),
                head_revision: Some(1),
            },
            true,
            "cl_marker = 'unmerged-cl-v1'\n",
        ),
    ];

    let cancel = CancellationToken::new();
    for (attempt_id, source, expect_fallback, expected_buck) in &cases {
        let ws = ws_mgr.prepare_attempt(attempt_id).expect("prepare attempt");
        let checkout = fetcher
            .fetch_checkout(&ws, Some(source), &cancel)
            .await
            .unwrap_or_else(|e| panic!("real libra fetch_checkout failed for {attempt_id}: {e}"));
        assert_eq!(checkout.commit_sha, source.commit_sha);
        assert_eq!(
            checkout.used_full_fetch_fallback, *expect_fallback,
            "unexpected fallback flag for {attempt_id}"
        );
        assert_eq!(
            fs::read_to_string(ws.src_dir.join("smoke/BUCK")).expect("read checked-out BUCK"),
            *expected_buck,
            "checked-out smoke/BUCK content mismatch for {attempt_id}"
        );
        assert!(
            !ws.auth_dir.exists(),
            "auth_dir must be deleted immediately after real libra fetch for {attempt_id}"
        );

        let exec_req = ExecutionRequest {
            operation: Default::default(),
            compile_scope: None,
            attempt_id: (*attempt_id).to_owned(),
            attempt_iso: ws.attempt_iso.clone(),
            workdir: ws.src_dir.clone(),
            targets: vec!["//smoke:ok".to_owned()],
            timeout: Duration::from_secs(30),
        };
        let (ev_tx, mut ev_rx) = mpsc::channel(32);
        let outcome = remote
            .execute(exec_req, ev_tx, cancel.clone())
            .await
            .unwrap_or_else(|e| panic!("remote buck2 execute failed for {attempt_id}: {e}"));
        let mut combined_output = String::new();
        while let Ok(ev) = ev_rx.try_recv() {
            if let ExecutionEvent::OutputChunk(text) = ev {
                combined_output.push_str(&text);
            }
        }
        assert!(outcome.success, "buck2 build must succeed for {attempt_id}");
        assert!(
            combined_output.contains("BUILD SUCCEEDED"),
            "expected build output for {attempt_id}, got: {combined_output}"
        );
        assert!(
            !ws.src_dir.join("buck-out").join(&ws.attempt_iso).exists(),
            "Stage 1: buck2-agent must clean buck-out/<iso> for {attempt_id}"
        );
        assert!(
            !state_root.join(&ws.attempt_iso).exists(),
            "Stage 1: buck2-agent must clean <state_root>/<iso> for {attempt_id}"
        );
        ws_mgr
            .cleanup_attempt(attempt_id, true)
            .expect("stage 2 cleanup");
    }

    assert_eq!(
        fs::read_dir(ws_mgr.attempts_root())
            .expect("read attempts root")
            .count(),
        0,
        "attempts root must be empty after real libra E2E runs"
    );
    assert!(
        non_control_auth_entries(&ws_mgr.auth_root()).is_empty(),
        "auth root must have zero attempt subdirs after real libra E2E runs"
    );

    agent_srv.shutdown().await;
    git_http.shutdown().await;
}
