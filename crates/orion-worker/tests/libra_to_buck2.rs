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
    if [ -f .libra_mock/commits ] && grep -Fxq "$spec" .libra_mock/commits; then
      printf '%s\n' "$spec"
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
    let remote = RemoteBuck2Executor::new(RemoteBuck2Config::new(agent_srv.base_url.clone(), 1))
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
        RemoteBuck2Executor::new(RemoteBuck2Config::new(agent_srv.base_url.clone(), 1))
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
        RemoteBuck2Executor::new(RemoteBuck2Config::new(agent_srv.base_url.clone(), 1))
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
        RemoteBuck2Executor::new(RemoteBuck2Config::new(agent_srv.base_url.clone(), 1))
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
