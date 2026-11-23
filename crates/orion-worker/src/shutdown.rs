use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use thiserror::Error;
use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio::task::JoinHandle;

use crate::coordinator::TaskCoordinator;
use crate::executor::BuildExecutor;
use crate::executor::buck2_agent::{
    AGENT_DEGRADED_FILE, AGENT_RECOVERY_LOCK_FILE, AgentDegradedRecord, Buck2Agent,
    INFLIGHT_EXECS_DIR,
};
use crate::executor::buck2_remote::RemoteBuck2Executor;
use crate::scorpio::ScorpioWorkspaceProvider;
use crate::workspace::{
    BOOT_EPOCH_FILE, BOOT_EPOCH_LOCK_FILE, WorkerInstanceLock, WorkspaceError, WorkspaceManager,
};
use crate::ws::TaggedManagedWsHandle;

/// Default graceful shutdown window (`10s`) for stopping an active attempt cleanly before force
/// aborting and preserving unconfirmed workspaces.
pub const DEFAULT_SHUTDOWN_GRACE_PERIOD: Duration = Duration::from_secs(10);

const BOOT_EPOCH_TMP_FILE: &str = ".boot_epoch.tmp";

/// Errors from monotonic `worker_boot_seq` allocation via `<auth_root>/.boot_epoch.lock`.
#[derive(Debug, Error)]
pub enum BootEpochError {
    #[error("boot epoch I/O error at {context}: {source}")]
    Io {
        context: String,
        #[source]
        source: io::Error,
    },
    #[error("corrupt boot epoch file at '{path}': {reason}")]
    Corrupt { path: PathBuf, reason: String },
    #[error("boot epoch overflow at '{path}': current value reached u64::MAX")]
    Overflow { path: PathBuf },
}

/// Atomically allocates the next strictly increasing `worker_boot_seq` (`>= 1`) under the
/// non-replaced `O_CLOEXEC` lock file `<auth_root>/.boot_epoch.lock` (`flock(LOCK_EX)`).
///
/// Fail-closed invariants:
/// - Cleans any leftover `.boot_epoch.tmp` before reading `.boot_epoch`.
/// - Rejects symlinks, non-regular files, empty/corrupt/zero values (`BootEpochError::Corrupt`),
///   and `u64::MAX` (`BootEpochError::Overflow`).
/// - Persists via `.boot_epoch.tmp` (`0600`) -> `fsync` -> atomic `rename` -> parent dir `fsync`.
pub fn allocate_worker_boot_seq(auth_root: &Path) -> Result<u64, BootEpochError> {
    fs::create_dir_all(auth_root).map_err(|source| BootEpochError::Io {
        context: format!("create auth_root '{}'", auth_root.display()),
        source,
    })?;
    let _ = fs::set_permissions(auth_root, fs::Permissions::from_mode(0o700));

    let lock_path = auth_root.join(BOOT_EPOCH_LOCK_FILE);
    reject_symlink_if_exists(&lock_path)?;
    // Rust stdlib `OpenOptions::open` sets `O_CLOEXEC` on Unix so child processes never inherit it.
    let lock_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|source| BootEpochError::Io {
            context: format!("open boot epoch lock '{}'", lock_path.display()),
            source,
        })?;
    let _ = fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o600));
    flock_exclusive_blocking(&lock_file, &lock_path)?;

    // Clean any leftover `.boot_epoch.tmp` from a prior mid-write crash.
    let tmp_path = auth_root.join(BOOT_EPOCH_TMP_FILE);
    match fs::symlink_metadata(&tmp_path) {
        Ok(meta) => {
            if meta.is_dir() {
                return Err(BootEpochError::Corrupt {
                    path: tmp_path,
                    reason: "leftover .boot_epoch.tmp is a directory".to_owned(),
                });
            }
            fs::remove_file(&tmp_path).map_err(|source| BootEpochError::Io {
                context: format!("remove stale '{}'", tmp_path.display()),
                source,
            })?;
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(BootEpochError::Io {
                context: format!("stat '{}'", tmp_path.display()),
                source,
            });
        }
    }

    let epoch_path = auth_root.join(BOOT_EPOCH_FILE);
    let current: u64 = match fs::symlink_metadata(&epoch_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(BootEpochError::Corrupt {
                    path: epoch_path,
                    reason: "must be a regular non-symlink file".to_owned(),
                });
            }
            let raw = fs::read_to_string(&epoch_path).map_err(|err| BootEpochError::Corrupt {
                path: epoch_path.clone(),
                reason: format!("failed reading UTF-8 content: {err}"),
            })?;
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(BootEpochError::Corrupt {
                    path: epoch_path,
                    reason: "file is empty".to_owned(),
                });
            }
            let parsed = trimmed
                .parse::<u64>()
                .map_err(|err| BootEpochError::Corrupt {
                    path: epoch_path.clone(),
                    reason: format!("invalid u64 '{trimmed}': {err}"),
                })?;
            if parsed == 0 {
                return Err(BootEpochError::Corrupt {
                    path: epoch_path,
                    reason: "boot epoch must be a positive integer (>= 1)".to_owned(),
                });
            }
            parsed
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => 0,
        Err(source) => {
            return Err(BootEpochError::Io {
                context: format!("stat '{}'", epoch_path.display()),
                source,
            });
        }
    };

    let next = current
        .checked_add(1)
        .ok_or_else(|| BootEpochError::Overflow {
            path: epoch_path.clone(),
        })?;

    {
        let mut tmp_file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp_path)
            .map_err(|source| BootEpochError::Io {
                context: format!("create '{}'", tmp_path.display()),
                source,
            })?;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
        tmp_file
            .write_all(format!("{next}\n").as_bytes())
            .map_err(|source| BootEpochError::Io {
                context: format!("write '{}'", tmp_path.display()),
                source,
            })?;
        tmp_file.sync_all().map_err(|source| BootEpochError::Io {
            context: format!("fsync '{}'", tmp_path.display()),
            source,
        })?;
    }

    fs::rename(&tmp_path, &epoch_path).map_err(|source| BootEpochError::Io {
        context: format!(
            "atomic rename '{}' -> '{}'",
            tmp_path.display(),
            epoch_path.display()
        ),
        source,
    })?;
    sync_dir(auth_root)?;

    // `_lock_file` stays alive until here, releasing `LOCK_EX` on drop.
    drop(lock_file);
    Ok(next)
}

fn reject_symlink_if_exists(path: &Path) -> Result<(), BootEpochError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(BootEpochError::Corrupt {
            path: path.to_path_buf(),
            reason: "symlink not permitted for control file".to_owned(),
        }),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(BootEpochError::Io {
            context: format!("lstat '{}'", path.display()),
            source,
        }),
    }
}

fn flock_exclusive_blocking(file: &File, path: &Path) -> Result<(), BootEpochError> {
    loop {
        // SAFETY: `file.as_raw_fd()` is a valid open descriptor for the duration of this call.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(BootEpochError::Io {
            context: format!("flock(LOCK_EX) '{}'", path.display()),
            source: err,
        });
    }
}

fn sync_dir(dir: &Path) -> Result<(), BootEpochError> {
    let dir_file = File::open(dir).map_err(|source| BootEpochError::Io {
        context: format!("open dir '{}' for fsync", dir.display()),
        source,
    })?;
    dir_file.sync_all().map_err(|source| BootEpochError::Io {
        context: format!("fsync dir '{}'", dir.display()),
        source,
    })
}

/// Errors that prevent `orion-worker run` from even starting (instance lock held or corrupt
/// `.boot_epoch`).
#[derive(Debug, Error)]
pub enum StartupReconcileError {
    #[error("worker instance lock failed: {0}")]
    InstanceLock(#[from] WorkspaceError),
    #[error("worker boot epoch allocation failed: {0}")]
    BootEpoch(#[from] BootEpochError),
}

/// Outcome of the strict startup reconciliation barrier for `orion-worker run`.
///
/// Holds the lifetime [`WorkerInstanceLock`] so `<work_root>/auth/.worker_instance.lock` remains
/// locked for the entire worker process lifetime.
pub struct StartupReconcileReport {
    pub worker_boot_seq: u64,
    pub confirmed: bool,
    pub degraded_reason: Option<String>,
    pub instance_lock: WorkerInstanceLock,
}

/// Executes the strict startup reconciliation fence for `orion-worker run`:
/// 1. Acquire lifetime `O_CLOEXEC` + `flock(LOCK_EX | LOCK_NB)` `<work_root>/auth/.worker_instance.lock`.
/// 2. Allocate strictly monotonic `worker_boot_seq` via `<work_root>/auth/.boot_epoch.lock`.
/// 3. Inspect `.worker_dirty_workspaces.json` (fail-closed if present or corrupt).
/// 4. Reconcile `buck2-agent` (`RemoteBuck2Executor::reconcile_startup(worker_boot_seq)` or
///    `BuildExecutor::reconcile_startup()`) **STRICTLY BEFORE** touching any workspace.
/// 5. Invoke `ws_mgr.cleanup_orphans(confirmed)` and (when Scorpio backend)
///    `scorpio.reconcile_startup(confirmed)` — passing `confirmed = true` ONLY when BOTH dirty
///    state is absent AND `buck2-agent` reconciliation returned `200 clean`.
///
/// Whenever `confirmed == false` or either cleanup/reconcile step degrades, returns
/// `degraded_reason: Some(...)` so callers mark [`TaskCoordinator::mark_degraded`] and refuse new
/// tasks while preserving shared workspaces across restarts.
pub async fn run_worker_startup_reconcile(
    ws_mgr: &WorkspaceManager,
    scorpio: Option<&ScorpioWorkspaceProvider>,
    executor: &dyn BuildExecutor,
    remote_buck2: Option<&RemoteBuck2Executor>,
) -> Result<StartupReconcileReport, StartupReconcileError> {
    // Step 1: Lifetime exclusive non-blocking instance lock (`O_CLOEXEC`).
    let instance_lock = ws_mgr.acquire_instance_lock()?;

    // Step 2: Strictly monotonic `worker_boot_seq` via non-replaced `.boot_epoch.lock`.
    let worker_boot_seq = allocate_worker_boot_seq(&ws_mgr.auth_root())?;

    // Step 3: Inspect persistent `.worker_dirty_workspaces.json` BEFORE cleaning anything.
    let mut reasons: Vec<String> = Vec::new();
    let dirty_present = match ws_mgr.read_dirty_record() {
        Ok(None) => false,
        Ok(Some(rec)) => {
            reasons.push(format!(
                "uncleared .worker_dirty_workspaces.json ({} entries, schema_version={})",
                rec.entries.len(),
                rec.schema_version
            ));
            true
        }
        Err(err) => {
            reasons.push(format!(
                "corrupt/unreadable .worker_dirty_workspaces.json: {err}"
            ));
            true
        }
    };

    // Step 4: Reconcile `buck2-agent` STRICTLY BEFORE any workspace cleanup.
    let agent_confirmed = match remote_buck2 {
        Some(remote) => match remote.reconcile_startup(worker_boot_seq).await {
            Ok(_) => true,
            Err(err) => {
                reasons.push(format!("buck2-agent startup reconcile failed: {err}"));
                false
            }
        },
        None => match executor.reconcile_startup().await {
            Ok(()) => true,
            Err(err) => {
                reasons.push(format!("executor startup reconcile failed: {err}"));
                false
            }
        },
    };

    let confirmed = !dirty_present && agent_confirmed;

    // Step 5: Local workspace orphan cleanup (or preserve + persist dirty marker if !confirmed).
    if let Err(err) = ws_mgr.cleanup_orphans(confirmed) {
        reasons.push(format!("workspace orphan cleanup degraded: {err}"));
    }
    if let Some(ws_deg) = ws_mgr.degraded_reason()
        && !reasons.iter().any(|r| r.contains(&ws_deg))
    {
        reasons.push(ws_deg);
    }

    // Step 6: ScorpioFS startup reconciliation (ONLY destroys orphans when `confirmed == true`).
    if let Some(provider) = scorpio {
        let dirty_path = ws_mgr.dirty_workspaces_path();
        if let Err(err) = provider
            .reconcile_startup(confirmed, Some(&dirty_path))
            .await
        {
            reasons.push(format!("scorpio startup reconcile degraded: {err}"));
        }
        if let Some(sc_deg) = provider.degraded_reason()
            && !reasons.iter().any(|r| r.contains(&sc_deg))
        {
            reasons.push(sc_deg);
        }
    }

    let degraded_reason = if reasons.is_empty() {
        None
    } else {
        Some(reasons.join("; "))
    };

    Ok(StartupReconcileReport {
        worker_boot_seq,
        confirmed: confirmed && degraded_reason.is_none(),
        degraded_reason,
        instance_lock,
    })
}

/// Cooperative shutdown controller wired to `SIGTERM` and `SIGINT`.
#[derive(Clone, Debug)]
pub struct ShutdownController {
    tx: Arc<watch::Sender<bool>>,
}

impl Default for ShutdownController {
    fn default() -> Self {
        Self::new()
    }
}

impl ShutdownController {
    pub fn new() -> Self {
        let (tx, _rx) = watch::channel(false);
        Self { tx: Arc::new(tx) }
    }

    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.tx.subscribe()
    }

    pub fn trigger(&self) {
        self.tx.send_replace(true);
    }

    pub fn is_triggered(&self) -> bool {
        *self.tx.borrow()
    }

    /// Spawns a background task awaiting `SIGTERM` or `SIGINT` and triggering shutdown.
    pub fn install_signal_handler(&self) -> JoinHandle<()> {
        let ctrl = self.clone();
        tokio::spawn(async move {
            wait_for_os_signal().await;
            ctrl.trigger();
        })
    }
}

/// Resolves once either `SIGTERM` or `SIGINT` is received by the current process.
pub async fn wait_for_os_signal() {
    #[cfg(unix)]
    {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sigterm) => {
                tokio::select! {
                    _ = sigterm.recv() => {
                        tracing::info!("received SIGTERM, initiating graceful shutdown");
                    }
                    res = tokio::signal::ctrl_c() => {
                        if let Err(err) = res {
                            tracing::warn!(error = %err, "SIGINT listener failed");
                        } else {
                            tracing::info!("received SIGINT, initiating graceful shutdown");
                        }
                    }
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed installing SIGTERM handler; falling back to SIGINT");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Runs [`TaskCoordinator::run_managed`] until `shutdown_rx` triggers or the managed WS closes.
///
/// On shutdown signal, [`TaskCoordinator`] stops accepting new tasks, cancels any active attempt
/// within its configured grace period (default `10s`), confirms process stop before destroying
/// workspaces (preserving & degrading if unconfirmed), and closes the WebSocket session cleanly.
pub async fn run_coordinator_until_shutdown(
    coordinator: &mut TaskCoordinator,
    managed_ws: TaggedManagedWsHandle,
    shutdown_rx: watch::Receiver<bool>,
) {
    coordinator.run_managed(managed_ws, shutdown_rx).await;
}

/// Shared shutdown coordination state for `orion-worker buck2-agent`.
#[derive(Debug)]
pub struct AgentShutdownState {
    shutting_down: AtomicBool,
    shutdown_tx: watch::Sender<bool>,
    inflight_http_execs: AtomicUsize,
    tracked_exec_ids: AsyncMutex<HashSet<String>>,
}

impl Default for AgentShutdownState {
    fn default() -> Self {
        let (shutdown_tx, _rx) = watch::channel(false);
        Self {
            shutting_down: AtomicBool::new(false),
            shutdown_tx,
            inflight_http_execs: AtomicUsize::new(0),
            tracked_exec_ids: AsyncMutex::new(HashSet::new()),
        }
    }
}

impl AgentShutdownState {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn mark_shutting_down(&self) {
        self.shutting_down.store(true, Ordering::Release);
        // `send_replace` retains `true` even when zero watch receivers currently exist, so a
        // request paused between `is_shutting_down()` and `subscribe_shutdown()` still observes
        // `true` immediately without waiting for the request-body timeout.
        self.shutdown_tx.send_replace(true);
    }

    pub fn subscribe_shutdown(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::Acquire)
    }

    pub fn begin_http_exec(&self) {
        self.inflight_http_execs.fetch_add(1, Ordering::AcqRel);
    }

    pub fn end_http_exec(&self) {
        self.inflight_http_execs.fetch_sub(1, Ordering::AcqRel);
    }

    pub fn inflight_http_execs(&self) -> usize {
        self.inflight_http_execs.load(Ordering::Acquire)
    }

    pub async fn track_exec_id(&self, exec_id: String) {
        self.tracked_exec_ids.lock().await.insert(exec_id);
    }

    pub async fn untrack_exec_id(&self, exec_id: &str) {
        self.tracked_exec_ids.lock().await.remove(exec_id);
    }

    async fn snapshot_tracked_exec_ids(&self) -> Vec<String> {
        self.tracked_exec_ids.lock().await.iter().cloned().collect()
    }
}

/// Gracefully cancels every active execution inside `agent` on `SIGTERM`/`SIGINT`, waiting for
/// full process-group `ESRCH` and dual-directory cleanup before returning so `Buck2Agent` can drop
/// and reap `PreLockSpawner` cleanly.
///
/// Fail-closed guarantee: if any active execution fails cancellation or does not settle before
/// `grace` expires, this function aborts/joins remaining cancel tasks and **synchronously**
/// persists `<state_root>/.agent_degraded.json` under `<state_root>/.recovery.lock` BEFORE
/// returning `false` so unresolved executions are never silently dropped on shutdown.
pub async fn drain_agent_on_shutdown(
    agent: Arc<Buck2Agent>,
    state: Arc<AgentShutdownState>,
    grace: Duration,
) -> bool {
    state.mark_shutting_down();
    let deadline = Instant::now() + grace;
    let mut settled_ids: HashSet<String> = HashSet::new();
    let mut failed_reasons: Vec<String> = Vec::new();
    type CancelTaskResult = Result<
        crate::executor::buck2_agent::CancelExecResponse,
        (
            axum::http::StatusCode,
            crate::executor::buck2_agent::AgentErrorResponse,
        ),
    >;
    let mut pending_cancels: Vec<(String, JoinHandle<CancelTaskResult>)> = Vec::new();
    let mut in_flight_ids: HashSet<String> = HashSet::new();
    let inflight_dir = agent.state_root().join(INFLIGHT_EXECS_DIR);

    let mut timed_out = false;
    let mut scan_error: Option<String> = None;
    loop {
        let mut ids: HashSet<String> = HashSet::new();
        for id in state.snapshot_tracked_exec_ids().await {
            ids.insert(id);
        }
        let dir_empty = match inspect_inflight_execs_dir(&inflight_dir) {
            Ok((found_ids, empty)) => {
                for id in found_ids {
                    ids.insert(id);
                }
                empty
            }
            Err(err) => {
                scan_error = Some(err);
                false
            }
        };

        for id in ids {
            if !settled_ids.contains(&id) && in_flight_ids.insert(id.clone()) {
                let agent_clone = Arc::clone(&agent);
                let id_clone = id.clone();
                pending_cancels.push((
                    id,
                    tokio::spawn(async move { agent_clone.cancel_exec(&id_clone).await }),
                ));
            }
        }

        // Poll/collect completed cancel tasks without exceeding `deadline`.
        let mut still_running = Vec::new();
        for (id, mut handle) in pending_cancels.drain(..) {
            if handle.is_finished() {
                in_flight_ids.remove(&id);
                match handle.await {
                    Ok(Ok(_)) => {
                        settled_ids.insert(id);
                    }
                    Ok(Err((axum::http::StatusCode::NOT_FOUND, _))) => {
                        // Execution raced between middleware admission and `start_exec`: retry.
                    }
                    Ok(Err((status, err))) => {
                        settled_ids.insert(id.clone());
                        failed_reasons.push(format!(
                            "exec '{id}' cancel failed ({}): {}: {}",
                            status.as_u16(),
                            err.code,
                            err.message
                        ));
                    }
                    Err(join_err) => {
                        settled_ids.insert(id.clone());
                        failed_reasons.push(format!(
                            "exec '{id}' cancel task panicked/failed: {join_err}"
                        ));
                    }
                }
            } else {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    still_running.push((id, handle));
                } else {
                    let wait = remaining.min(Duration::from_millis(25));
                    match tokio::time::timeout(wait, &mut handle).await {
                        Ok(Ok(Ok(_))) => {
                            in_flight_ids.remove(&id);
                            settled_ids.insert(id);
                        }
                        Ok(Ok(Err((axum::http::StatusCode::NOT_FOUND, _)))) => {
                            in_flight_ids.remove(&id);
                        }
                        Ok(Ok(Err((status, err)))) => {
                            in_flight_ids.remove(&id);
                            settled_ids.insert(id.clone());
                            failed_reasons.push(format!(
                                "exec '{id}' cancel failed ({}): {}: {}",
                                status.as_u16(),
                                err.code,
                                err.message
                            ));
                        }
                        Ok(Err(join_err)) => {
                            in_flight_ids.remove(&id);
                            settled_ids.insert(id.clone());
                            failed_reasons
                                .push(format!("exec '{id}' cancel task failed: {join_err}"));
                        }
                        Err(_) => {
                            still_running.push((id, handle));
                        }
                    }
                }
            }
        }
        pending_cancels = still_running;

        // Re-inspect inflight dir AFTER collecting completed cancels so newly settled execs are
        // observed immediately; any read/entry error fails closed (`final_dir_empty = false`).
        let _ = dir_empty;
        let final_dir_empty = match inspect_inflight_execs_dir(&inflight_dir) {
            Ok((_, empty)) => empty,
            Err(err) => {
                scan_error = Some(err);
                false
            }
        };

        if pending_cancels.is_empty() && state.inflight_http_execs() == 0 && final_dir_empty {
            break;
        }
        if scan_error.is_some() && pending_cancels.is_empty() && state.inflight_http_execs() == 0 {
            // Cannot inspect `.inflight_execs` safely and no further tracked cancels remain: fail
            // closed immediately rather than spinning until grace timeout.
            break;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Collect every unresolved execution and abort/join unfinished cancel handles cleanly.
    let mut unresolved: Vec<String> = Vec::new();
    for (id, handle) in pending_cancels {
        handle.abort();
        let _ = handle.await;
        unresolved.push(id);
    }
    match inspect_inflight_execs_dir(&inflight_dir) {
        Ok((found_ids, _)) => {
            for id in found_ids {
                if !unresolved.iter().any(|u| u == &id) {
                    unresolved.push(id);
                }
            }
        }
        Err(err) => {
            if scan_error.is_none() {
                scan_error = Some(err);
            }
        }
    }
    for id in state.snapshot_tracked_exec_ids().await {
        if !settled_ids.contains(&id) && !unresolved.iter().any(|u| u == &id) {
            unresolved.push(id);
        }
    }

    let has_unresolved = timed_out
        || scan_error.is_some()
        || !unresolved.is_empty()
        || !failed_reasons.is_empty()
        || state.inflight_http_execs() > 0;
    if has_unresolved {
        let mut reason_parts = failed_reasons;
        if let Some(err) = scan_error {
            reason_parts.push(err);
        }
        if !unresolved.is_empty() {
            reason_parts.push(format!(
                "buck2-agent shutdown grace expired with unresolved execs: [{}]",
                unresolved.join(", ")
            ));
        } else if timed_out {
            reason_parts.push(format!(
                "buck2-agent shutdown grace expired with {} inflight HTTP exec(s)",
                state.inflight_http_execs()
            ));
        }
        let reason = reason_parts.join("; ");
        if let Err(err) = persist_agent_degraded_sync(agent.state_root(), &reason, &unresolved) {
            tracing::error!(
                error = %err,
                "failed persisting .agent_degraded.json during shutdown drain timeout"
            );
        }
        return false;
    }

    true
}

/// Inspects `<state_root>/.inflight_execs` fail-closed.
///
/// Only `ErrorKind::NotFound` is treated as empty; every other directory-open or entry-read I/O
/// error returns `Err(...)` so callers persist degraded state rather than treating an unreadable
/// directory as clean.
fn inspect_inflight_execs_dir(inflight_dir: &Path) -> Result<(Vec<String>, bool), String> {
    let read_dir = match fs::read_dir(inflight_dir) {
        Ok(rd) => rd,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), true)),
        Err(err) => {
            return Err(format!(
                "failed reading inflight dir '{}': {err}",
                inflight_dir.display()
            ));
        }
    };

    let mut ids = Vec::new();
    let mut is_empty = true;
    for entry_res in read_dir {
        let entry = entry_res.map_err(|err| {
            format!(
                "failed reading entry in inflight dir '{}': {err}",
                inflight_dir.display()
            )
        })?;
        is_empty = false;
        if let Some(fname) = entry.file_name().to_str()
            && let Some(stem) = fname.strip_suffix(".json")
            && !stem.is_empty()
        {
            ids.push(stem.to_owned());
        }
    }
    Ok((ids, is_empty))
}

fn persist_agent_degraded_sync(
    state_root: &Path,
    reason: &str,
    unresolved_execs: &[String],
) -> Result<(), BootEpochError> {
    fs::create_dir_all(state_root).map_err(|source| BootEpochError::Io {
        context: format!("create state_root '{}'", state_root.display()),
        source,
    })?;
    let lock_path = state_root.join(AGENT_RECOVERY_LOCK_FILE);
    reject_symlink_if_exists(&lock_path)?;
    let lock_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|source| BootEpochError::Io {
            context: format!("open '{}'", lock_path.display()),
            source,
        })?;
    flock_exclusive_blocking(&lock_file, &lock_path)?;

    let target_path = state_root.join(AGENT_DEGRADED_FILE);

    // Fail-closed merge: under `.recovery.lock`, inspect any existing `.agent_degraded.json`.
    // - If valid: merge its `reason` and all `preserved_paths` (including external paths outside
    //   `state_root`) so prior recovery evidence is NEVER erased!
    // - If corrupt, unreadable, or a symlink: preserve the existing file untouched and return Err
    //   fail-closed so recovery cannot silently lose prior degraded evidence.
    let mut merged_reasons: Vec<String> = Vec::new();
    let mut preserved_paths: Vec<String> = Vec::new();
    match fs::symlink_metadata(&target_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(BootEpochError::Corrupt {
                    path: target_path,
                    reason: "existing .agent_degraded.json is not a regular non-symlink file; preserving fail-closed".to_owned(),
                });
            }
            let existing_raw = fs::read_to_string(&target_path).map_err(|err| {
                BootEpochError::Corrupt {
                    path: target_path.clone(),
                    reason: format!(
                        "existing .agent_degraded.json is unreadable ({err}); preserving fail-closed"
                    ),
                }
            })?;
            let existing: AgentDegradedRecord =
                serde_json::from_str(&existing_raw).map_err(|err| BootEpochError::Corrupt {
                    path: target_path.clone(),
                    reason: format!(
                        "existing .agent_degraded.json is corrupt ({err}); preserving fail-closed"
                    ),
                })?;
            if existing.schema_version != 1 {
                return Err(BootEpochError::Corrupt {
                    path: target_path,
                    reason: format!(
                        "existing .agent_degraded.json has unsupported schema_version {}; preserving fail-closed",
                        existing.schema_version
                    ),
                });
            }
            if !existing.reason.trim().is_empty() {
                merged_reasons.push(existing.reason);
            }
            for p in existing.preserved_paths {
                if !p.is_empty() && !preserved_paths.iter().any(|cur| cur == &p) {
                    preserved_paths.push(p);
                }
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(BootEpochError::Io {
                context: format!("stat existing '{}'", target_path.display()),
                source,
            });
        }
    }

    if !reason.trim().is_empty() && !merged_reasons.iter().any(|r| r == reason) {
        merged_reasons.push(reason.to_owned());
    }
    let state_root_str = state_root.to_string_lossy().into_owned();
    if !preserved_paths.iter().any(|cur| cur == &state_root_str) {
        preserved_paths.push(state_root_str);
    }
    for id in unresolved_execs {
        let marker = state_root
            .join(INFLIGHT_EXECS_DIR)
            .join(format!("{id}.json"))
            .to_string_lossy()
            .into_owned();
        if !preserved_paths.iter().any(|cur| cur == &marker) {
            preserved_paths.push(marker);
        }
    }

    let record = AgentDegradedRecord {
        schema_version: 1,
        reason: merged_reasons.join("; "),
        preserved_paths,
        recorded_at_utc: chrono::Utc::now().to_rfc3339(),
    };
    let payload = serde_json::to_vec_pretty(&record).map_err(|err| BootEpochError::Corrupt {
        path: target_path.clone(),
        reason: format!("serialize degraded record: {err}"),
    })?;

    let tmp_path = state_root.join(".agent_degraded.json.shutdown.tmp");
    let _ = fs::remove_file(&tmp_path);
    {
        let mut tmp_file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp_path)
            .map_err(|source| BootEpochError::Io {
                context: format!("create '{}'", tmp_path.display()),
                source,
            })?;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
        tmp_file
            .write_all(&payload)
            .map_err(|source| BootEpochError::Io {
                context: format!("write '{}'", tmp_path.display()),
                source,
            })?;
        tmp_file.sync_all().map_err(|source| BootEpochError::Io {
            context: format!("fsync '{}'", tmp_path.display()),
            source,
        })?;
    }
    fs::rename(&tmp_path, &target_path).map_err(|source| BootEpochError::Io {
        context: format!(
            "rename '{}' -> '{}'",
            tmp_path.display(),
            target_path.display()
        ),
        source,
    })?;
    sync_dir(state_root)?;
    drop(lock_file);
    Ok(())
}
