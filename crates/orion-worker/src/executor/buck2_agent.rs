use std::collections::HashMap;
use std::ffi::{CString, OsStr};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::unix::AsyncFd;
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};
use tokio::time::sleep;

pub const AGENT_INSTANCE_LOCK_FILE: &str = ".agent_instance.lock";
pub const AGENT_RECOVERY_LOCK_FILE: &str = ".recovery.lock";
pub const AGENT_DEGRADED_FILE: &str = ".agent_degraded.json";
pub const INFLIGHT_EXECS_DIR: &str = ".inflight_execs";
pub const RECONCILE_OWNER_FILE: &str = ".reconcile_owner.json";

/// Control files/directories inside `<state_root>` preserved by startup orphan cleanup.
pub const RESERVED_STATE_CONTROL_FILES: &[&str] = &[
    AGENT_INSTANCE_LOCK_FILE,
    AGENT_RECOVERY_LOCK_FILE,
    AGENT_DEGRADED_FILE,
    INFLIGHT_EXECS_DIR,
    RECONCILE_OWNER_FILE,
];

pub const AGENT_DEGRADED_SCHEMA_VERSION: u32 = 1;
pub const INFLIGHT_EXEC_SCHEMA_VERSION: u32 = 1;
pub const MAX_ATTEMPT_ISO_LEN: usize = 64;

const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_POST_EXIT_PGID_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_EXEC_ERR_EOF_TIMEOUT: Duration = Duration::from_secs(5);
const STREAM_CHUNK_BYTES: usize = 8 * 1024;
const NDJSON_CHANNEL_CAPACITY: usize = 64;

const SPAWN_MSG_MAGIC: u32 = 0x4F52_4232; // "ORB2"
const SPAWN_REPLY_MAGIC: u32 = 0x4F52_4252; // "ORBR"
#[cfg(test)]
const SPAWN_FLAG_TEST_M_GATE: u32 = 1 << 0;
#[cfg(test)]
const SPAWN_FLAG_TEST_PRE_SETPGID_GATE: u32 = 1 << 1;
const SPAWN_MAX_MSG_BYTES: usize = 60 * 1024;
const SPAWN_MAX_ARGS: usize = 256;
const SPAWN_MAX_ENVS: usize = 128;
#[cfg(test)]
const SPAWN_MAX_FDS: usize = 9;
#[cfg(not(test))]
const SPAWN_MAX_FDS: usize = 5;

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Errors returned by `buck2-agent` validation, startup, and internal execution helpers.
#[derive(Debug, Error)]
pub enum Buck2AgentError {
    #[error("invalid target '{target}': {reason}")]
    InvalidTarget { target: String, reason: String },
    #[error("invalid attempt_iso '{attempt_iso}': {reason}")]
    InvalidAttemptIso { attempt_iso: String, reason: String },
    #[error("invalid exec_id '{exec_id}': {reason}")]
    InvalidExecId { exec_id: String, reason: String },
    #[error("invalid request: {reason}")]
    InvalidRequest { reason: String },
    #[error("agent instance lock is already held at {path} (EWOULDBLOCK)")]
    InstanceLockHeld { path: PathBuf },
    #[error("agent is degraded: {reason}")]
    Degraded { reason: String },
    #[error("duplicate active exec_id '{exec_id}'")]
    DuplicateExecId { exec_id: String },
    #[error("pre-lock spawner error ({context}): {reason}")]
    Spawner { context: String, reason: String },
    #[error("agent I/O error ({context}): {source}")]
    Io {
        context: String,
        #[source]
        source: io::Error,
    },
}

/// Validates a Buck2 target using BOTH `orion_contracts::ids::validate_target` AND strict worker
/// defenses against ASCII control characters (`0x00..=0x1F`, `0x7F`), leading/trailing whitespace,
/// and leading `-` flag injection.
pub fn validate_worker_target(target: &str) -> Result<(), Buck2AgentError> {
    if target.is_empty() {
        return Err(Buck2AgentError::InvalidTarget {
            target: target.to_owned(),
            reason: "target must not be empty".to_owned(),
        });
    }
    if target.starts_with('-') {
        return Err(Buck2AgentError::InvalidTarget {
            target: target.to_owned(),
            reason: "target must not start with '-' (flag injection rejected)".to_owned(),
        });
    }
    if target.trim() != target {
        return Err(Buck2AgentError::InvalidTarget {
            target: target.to_owned(),
            reason: "target must not contain leading or trailing whitespace".to_owned(),
        });
    }
    if target.bytes().any(|b| b <= 0x1F || b == 0x7F)
        || target.chars().any(|c| c.is_control() || c == '\u{FEFF}')
    {
        return Err(Buck2AgentError::InvalidTarget {
            target: target.to_owned(),
            reason: "target must not contain ASCII or Unicode control characters".to_owned(),
        });
    }
    if let Err(err) = orion_contracts::ids::validate_target(target) {
        return Err(Buck2AgentError::InvalidTarget {
            target: target.to_owned(),
            reason: err.error.message,
        });
    }
    Ok(())
}

/// Validates single-layer `--isolation-dir` name: `^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`, explicitly
/// rejecting `/`, `\`, `..`, NUL, and control characters.
pub fn validate_attempt_iso(attempt_iso: &str) -> Result<(), Buck2AgentError> {
    if attempt_iso.is_empty() || attempt_iso.len() > MAX_ATTEMPT_ISO_LEN {
        return Err(Buck2AgentError::InvalidAttemptIso {
            attempt_iso: attempt_iso.to_owned(),
            reason: format!("attempt_iso must be 1..={MAX_ATTEMPT_ISO_LEN} ASCII characters"),
        });
    }
    if attempt_iso.contains("..")
        || attempt_iso.contains('/')
        || attempt_iso.contains('\\')
        || attempt_iso.bytes().any(|b| b <= 0x1F || b == 0x7F)
    {
        return Err(Buck2AgentError::InvalidAttemptIso {
            attempt_iso: attempt_iso.to_owned(),
            reason:
                "attempt_iso must be a single-layer name without '/', '\\', '..', or control chars"
                    .to_owned(),
        });
    }
    let bytes = attempt_iso.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(Buck2AgentError::InvalidAttemptIso {
            attempt_iso: attempt_iso.to_owned(),
            reason: "attempt_iso must start with an ASCII alphanumeric character".to_owned(),
        });
    }
    if !bytes[1..]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(Buck2AgentError::InvalidAttemptIso {
            attempt_iso: attempt_iso.to_owned(),
            reason: "attempt_iso may only contain [A-Za-z0-9._-]".to_owned(),
        });
    }
    Ok(())
}

/// Validates `exec_id` against `orion_contracts::ids::validate_id` so `.inflight_execs/<exec_id>.json`
/// can never traverse directories or contain control characters.
pub fn validate_exec_id(exec_id: &str) -> Result<(), Buck2AgentError> {
    orion_contracts::ids::validate_id("exec_id", exec_id).map_err(|err| {
        Buck2AgentError::InvalidExecId {
            exec_id: exec_id.to_owned(),
            reason: err.error.message,
        }
    })
}

fn validate_cwd(cwd: &Path) -> Result<PathBuf, Buck2AgentError> {
    if !cwd.is_absolute() {
        return Err(Buck2AgentError::InvalidRequest {
            reason: format!("cwd must be an absolute path: {}", cwd.display()),
        });
    }
    if cwd.as_os_str().as_bytes().contains(&0) {
        return Err(Buck2AgentError::InvalidRequest {
            reason: "cwd contains interior NUL byte".to_owned(),
        });
    }
    for comp in cwd.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(Buck2AgentError::InvalidRequest {
                reason: format!("cwd must not contain '..': {}", cwd.display()),
            });
        }
    }
    let meta = fs::metadata(cwd).map_err(|err| Buck2AgentError::InvalidRequest {
        reason: format!("cwd '{}' is not accessible: {err}", cwd.display()),
    })?;
    if !meta.is_dir() {
        return Err(Buck2AgentError::InvalidRequest {
            reason: format!("cwd '{}' is not a directory", cwd.display()),
        });
    }
    Ok(cwd.to_path_buf())
}

/// Lifecycle phases for a live execution inside `buck2-agent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecLifecycle {
    ReservedSpawning,
    HandshakePending { child_pid: i32 },
    WaitingGate { pgid: i32 },
    Running { pgid: i32 },
}

/// Persistent `.agent_degraded.json` record surviving container/agent restarts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentDegradedRecord {
    pub schema_version: u32,
    pub reason: String,
    pub preserved_paths: Vec<String>,
    pub recorded_at_utc: String,
}

/// Persistent `.inflight_execs/<exec_id>.json` record (`"spawning"` -> `"running"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InflightExecRecord {
    pub schema_version: u32,
    pub exec_id: String,
    pub attempt_iso: String,
    pub cwd: String,
    pub state: String,
    pub pgid: Option<i32>,
    pub leader_start_ticks: Option<u64>,
    pub recorded_at_utc: String,
}

/// HTTP `POST /v1/exec` request body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentExecRequest {
    pub exec_id: String,
    pub attempt_iso: String,
    pub cwd: PathBuf,
    pub targets: Vec<String>,
}

/// NDJSON event streamed by `POST /v1/exec`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentExecEvent {
    Stdout {
        data: String,
    },
    Stderr {
        data: String,
    },
    Exit {
        success: bool,
        exit_code: Option<i32>,
        cleanup_ok: bool,
        cleanup_error: Option<String>,
    },
}

/// JSON body returned by `GET /health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHealthResponse {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentErrorResponse {
    pub code: String,
    pub message: String,
}

/// Optional deterministic test hooks for verifying dual-barrier handshakes, bounded `err_r` EOF,
/// and dual-directory cleanup failure degradation (compiled ONLY in `#[cfg(test)]` builds).
#[cfg(test)]
#[derive(Default)]
pub struct Buck2AgentTestHooks {
    pub fail_buck_out_cleanup: bool,
    pub fail_state_home_cleanup: bool,
    pub fail_orphan_cleanup: bool,
    /// Optional gate FDs `(mn_w, mr_r)` passed through `SCM_RIGHTS` for `M` pre-exit pause.
    pub m_pre_exit_gate: StdMutex<Option<(OwnedFd, OwnedFd)>>,
    /// Optional gate FDs `(notify_w, release_r)` passed through `SCM_RIGHTS` for `child`
    /// pre-`setpgid` pause.
    pub pre_setpgid_gate: StdMutex<Option<(OwnedFd, OwnedFd)>>,
    /// Records the observed `err_r` EOF elapsed time after `'G'` is sent.
    pub last_err_pipe_eof_ms: StdMutex<Option<u128>>,
    /// Optional notification signaled immediately when `pgid_esrch` is confirmed.
    pub pgid_esrch_notified: Option<Arc<tokio::sync::Notify>>,
}

#[cfg(test)]
impl std::fmt::Debug for Buck2AgentTestHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Buck2AgentTestHooks")
            .field("fail_buck_out_cleanup", &self.fail_buck_out_cleanup)
            .field("fail_state_home_cleanup", &self.fail_state_home_cleanup)
            .field("fail_orphan_cleanup", &self.fail_orphan_cleanup)
            .finish()
    }
}

/// Configuration for [`Buck2Agent`].
#[derive(Debug, Clone)]
pub struct Buck2AgentConfig {
    pub state_root: PathBuf,
    pub buck2_bin: PathBuf,
    pub handshake_timeout: Duration,
    pub post_exit_pgid_timeout: Duration,
    pub exec_err_eof_timeout: Duration,
    #[cfg(test)]
    pub test_hooks: Option<Arc<Buck2AgentTestHooks>>,
}

impl Buck2AgentConfig {
    pub fn new(state_root: PathBuf) -> Self {
        Self {
            state_root,
            buck2_bin: PathBuf::from("buck2"),
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            post_exit_pgid_timeout: DEFAULT_POST_EXIT_PGID_TIMEOUT,
            exec_err_eof_timeout: DEFAULT_EXEC_ERR_EOF_TIMEOUT,
            #[cfg(test)]
            test_hooks: None,
        }
    }
}

/// Permanent pre-lock spawner process forked BEFORE `.agent_instance.lock` is opened.
///
/// Because `PreLockSpawner` is forked prior to acquiring `.agent_instance.lock` and closes all extra
/// FDs to `{0, 1, 2, sock_c}`, it NEVER inherits the instance lock or any build/daemon FDs.
pub struct PreLockSpawner {
    sock: AsyncMutex<AsyncFd<OwnedFd>>,
    next_seq: AtomicU64,
    spawner_pid: i32,
}

impl std::fmt::Debug for PreLockSpawner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreLockSpawner")
            .field("spawner_pid", &self.spawner_pid)
            .finish()
    }
}

impl PreLockSpawner {
    /// Spawns the pre-lock spawner child over an anonymous `AF_UNIX`
    /// `SOCK_SEQPACKET | SOCK_CLOEXEC` socketpair and waits for the `'R'` ready byte.
    pub fn spawn() -> Result<Self, Buck2AgentError> {
        let mut fds = [-1 as libc::c_int; 2];
        // SAFETY: `fds` is a valid 2-element array.
        let rc = unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                0,
                fds.as_mut_ptr(),
            )
        };
        if rc != 0 {
            return Err(Buck2AgentError::Io {
                context: "socketpair(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC)".to_owned(),
                source: io::Error::last_os_error(),
            });
        }
        // SAFETY: `socketpair` succeeded and returned two owned descriptors.
        let parent_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let child_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };

        // SAFETY: The child immediately runs `spawner_child_main`, which uses ONLY direct libc
        // syscalls and stack memory (zero heap allocations, zero locks) before exiting via `_exit`.
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(Buck2AgentError::Io {
                context: "fork(PreLockSpawner)".to_owned(),
                source: io::Error::last_os_error(),
            });
        }
        if pid == 0 {
            // Child process (`spawner`): transfer raw fd without running Rust Drop on parent_fd
            // after closing it directly.
            let p_raw = parent_fd.into_raw_fd();
            let c_raw = child_fd.into_raw_fd();
            // SAFETY: closing parent end in child.
            unsafe {
                libc::close(p_raw);
            }
            spawner_child_main(c_raw);
        }

        // Parent process: close child end immediately.
        drop(child_fd);

        // Wait for `'R'` ready byte from spawner (bounded timeout).
        let ready = wait_read_one_byte_blocking(parent_fd.as_raw_fd(), Duration::from_secs(5));
        match ready {
            Ok(Some(b'R')) => {}
            Ok(other) => {
                drop(parent_fd);
                reap_spawner_pid(pid);
                return Err(Buck2AgentError::Spawner {
                    context: "startup handshake".to_owned(),
                    reason: format!("expected 'R' ready byte from PreLockSpawner, got {other:?}"),
                });
            }
            Err(err) => {
                drop(parent_fd);
                reap_spawner_pid(pid);
                return Err(Buck2AgentError::Spawner {
                    context: "startup handshake".to_owned(),
                    reason: format!("failed reading 'R' ready byte: {err}"),
                });
            }
        }

        set_nonblocking(parent_fd.as_raw_fd()).map_err(|source| Buck2AgentError::Io {
            context: "set O_NONBLOCK on PreLockSpawner socket".to_owned(),
            source,
        })?;
        let async_fd = AsyncFd::new(parent_fd).map_err(|source| Buck2AgentError::Io {
            context: "register PreLockSpawner socket with AsyncFd".to_owned(),
            source,
        })?;
        Ok(Self {
            sock: AsyncMutex::new(async_fd),
            next_seq: AtomicU64::new(1),
            spawner_pid: pid,
        })
    }

    pub fn pid(&self) -> i32 {
        self.spawner_pid
    }

    /// Sends a spawn request + `SCM_RIGHTS` FDs to the spawner and immediately closes the local
    /// passed FD copies (regardless of `sendmsg` outcome), then awaits the matching spawner reply
    /// after `spawner` finishes `waitpid(M, 0)`.
    #[allow(clippy::too_many_arguments)]
    async fn request_spawn(
        &self,
        flags: u32,
        cwd: &Path,
        exec_path: &Path,
        argv: &[CString],
        envp: &[CString],
        passed_fds: Vec<OwnedFd>,
        timeout: Duration,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> Result<i32, SpawnWaitError> {
        let req_seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let payload = match encode_spawn_message(req_seq, flags, cwd, exec_path, argv, envp) {
            Ok(p) => p,
            Err(err) => {
                drop(passed_fds);
                return Err(SpawnWaitError::Protocol(err.to_string()));
            }
        };

        if *cancel_rx.borrow() {
            drop(passed_fds);
            return Err(SpawnWaitError::Cancelled);
        }

        let sock_guard = tokio::select! {
            guard = self.sock.lock() => guard,
            _ = sleep(timeout) => {
                drop(passed_fds);
                return Err(SpawnWaitError::Timeout);
            }
            _ = wait_cancelled(cancel_rx) => {
                drop(passed_fds);
                return Err(SpawnWaitError::Cancelled);
            }
        };

        let raw_fds: Vec<RawFd> = passed_fds.iter().map(AsRawFd::as_raw_fd).collect();
        // Wait until socket is writable, send message + SCM_RIGHTS, then IMMEDIATELY close all
        // passed_fds regardless of success or error (Role 1 FD ownership contract).
        let send_res = loop {
            let mut writable = tokio::select! {
                w = sock_guard.writable() => match w {
                    Ok(g) => g,
                    Err(err) => break Err(err),
                },
                _ = sleep(timeout) => {
                    drop(passed_fds);
                    return Err(SpawnWaitError::Timeout);
                }
                _ = wait_cancelled(cancel_rx) => {
                    drop(passed_fds);
                    return Err(SpawnWaitError::Cancelled);
                }
            };
            match send_seqpacket_with_fds(sock_guard.as_raw_fd(), &payload, &raw_fds) {
                Ok(()) => break Ok(()),
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    writable.clear_ready();
                    continue;
                }
                Err(err) => break Err(err),
            }
        };
        // Role 1 mandatory immediate close on BOTH success and failure.
        drop(passed_fds);
        send_res.map_err(SpawnWaitError::Io)?;

        // Wait for spawner reply with matching `req_seq` (discards any stale late reply from a
        // prior timed-out spawn).
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(SpawnWaitError::Timeout);
            }
            let mut readable = tokio::select! {
                r = sock_guard.readable() => r.map_err(SpawnWaitError::Io)?,
                _ = sleep(remaining) => return Err(SpawnWaitError::Timeout),
                _ = wait_cancelled(cancel_rx) => return Err(SpawnWaitError::Cancelled),
            };
            let mut reply_buf = [0u8; 24];
            // SAFETY: `reply_buf` is a valid writable stack buffer.
            let n = unsafe {
                libc::recv(
                    sock_guard.as_raw_fd(),
                    reply_buf.as_mut_ptr().cast::<libc::c_void>(),
                    reply_buf.len(),
                    0,
                )
            };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::WouldBlock {
                    readable.clear_ready();
                    continue;
                }
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(SpawnWaitError::Io(err));
            }
            if n == 0 {
                return Err(SpawnWaitError::Io(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "PreLockSpawner socket closed before replying",
                )));
            }
            if n as usize != reply_buf.len() {
                return Err(SpawnWaitError::Protocol(format!(
                    "short spawner reply: {n} bytes"
                )));
            }
            let magic =
                u32::from_le_bytes([reply_buf[0], reply_buf[1], reply_buf[2], reply_buf[3]]);
            let status =
                i32::from_le_bytes([reply_buf[4], reply_buf[5], reply_buf[6], reply_buf[7]]);
            let child_pid =
                i32::from_le_bytes([reply_buf[8], reply_buf[9], reply_buf[10], reply_buf[11]]);
            let errno_val =
                i32::from_le_bytes([reply_buf[12], reply_buf[13], reply_buf[14], reply_buf[15]]);
            let reply_seq = u64::from_le_bytes([
                reply_buf[16],
                reply_buf[17],
                reply_buf[18],
                reply_buf[19],
                reply_buf[20],
                reply_buf[21],
                reply_buf[22],
                reply_buf[23],
            ]);
            if magic != SPAWN_REPLY_MAGIC {
                return Err(SpawnWaitError::Protocol(format!(
                    "bad spawner reply magic: 0x{magic:08x}"
                )));
            }
            if reply_seq < req_seq {
                // Late reply from a previously timed-out spawn; discard and continue reading.
                continue;
            }
            if reply_seq != req_seq {
                return Err(SpawnWaitError::Protocol(format!(
                    "unexpected spawner reply_seq {reply_seq} (expected {req_seq})"
                )));
            }
            if status != 0 || child_pid <= 0 {
                return Err(SpawnWaitError::SpawnerRejected {
                    status,
                    errno: errno_val,
                });
            }
            return Ok(child_pid);
        }
    }
}

impl Drop for PreLockSpawner {
    fn drop(&mut self) {
        // Close socket first by shutting down the socket fd so spawner wakes on EOF, then reap.
        if let Ok(guard) = self.sock.try_lock() {
            // SAFETY: shutting down our end signals EOF to spawner even if another ref exists.
            unsafe {
                libc::shutdown(guard.as_raw_fd(), libc::SHUT_RDWR);
            }
        }
        reap_spawner_pid(self.spawner_pid);
    }
}

#[derive(Debug, Error)]
enum SpawnWaitError {
    #[error("timed out waiting for PreLockSpawner reply")]
    Timeout,
    #[error("cancelled while waiting for PreLockSpawner reply")]
    Cancelled,
    #[error("PreLockSpawner rejected request (status={status}, errno={errno})")]
    SpawnerRejected { status: i32, errno: i32 },
    #[error("PreLockSpawner protocol error: {0}")]
    Protocol(String),
    #[error("PreLockSpawner I/O error: {0}")]
    Io(#[source] io::Error),
}

struct ActiveExecEntry {
    attempt_iso: String,
    lifecycle: ExecLifecycle,
    aborted: bool,
    #[cfg_attr(not(test), allow(dead_code))]
    go_w: Arc<StdMutex<Option<OwnedFd>>>,
    #[cfg_attr(not(test), allow(dead_code))]
    cancel_tx: watch::Sender<bool>,
}

struct AdmissionState {
    persistent_degraded: Option<AgentDegradedRecord>,
    active_execs: HashMap<String, ActiveExecEntry>,
}

/// Core resident `buck2-agent` service implementing `GET /health` and `POST /v1/exec`.
pub struct Buck2Agent {
    config: Buck2AgentConfig,
    agent_pid: i32,
    spawner: PreLockSpawner,
    _instance_lock_file: File,
    admission: AsyncMutex<AdmissionState>,
}

impl std::fmt::Debug for Buck2Agent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Buck2Agent")
            .field("state_root", &self.config.state_root)
            .field("agent_pid", &self.agent_pid)
            .field("spawner_pid", &self.spawner.pid())
            .finish()
    }
}

impl Buck2Agent {
    /// Starts `Buck2Agent` strictly following the `PreLockSpawner` zero-lock-inheritance sequence:
    /// 1. Fork `PreLockSpawner` (closes extra FDs to `{0, 1, 2, sock_c}`) and wait for `'R'`.
    /// 2. Open `<state_root>/.agent_instance.lock` with `O_CLOEXEC` and `flock(LOCK_EX | LOCK_NB)`.
    ///    On failure, drop/reap `PreLockSpawner` and fail immediately.
    /// 3. Enable `prctl(PR_SET_CHILD_SUBREAPER, 1)`.
    /// 4. Under `.recovery.lock` (`O_CLOEXEC`), inspect `.agent_degraded.json` and leftover
    ///    `.inflight_execs/*` (ONLY at startup): convert leftover inflight records to persistent
    ///    `.agent_degraded.json` (`503`), or when clean remove orphan `<state_root>/*` entries.
    pub fn start(config: Buck2AgentConfig) -> Result<Arc<Self>, Buck2AgentError> {
        // Step 1: Spawn PreLockSpawner strictly BEFORE opening `.agent_instance.lock`.
        let spawner = PreLockSpawner::spawn()?;

        // Step 2: Create state_root and acquire non-blocking exclusive `.agent_instance.lock`.
        fs::create_dir_all(&config.state_root).map_err(|source| Buck2AgentError::Io {
            context: format!("create state_root '{}'", config.state_root.display()),
            source,
        })?;
        let instance_lock_path = config.state_root.join(AGENT_INSTANCE_LOCK_FILE);
        let instance_lock_file = acquire_nonblocking_lock_cloexec(&instance_lock_path)?;

        // Step 3: Enable PR_SET_CHILD_SUBREAPER so orphaned grandchildren/double-forked children
        // are reparented directly to this agent process.
        // SAFETY: standard Linux prctl call with integer args.
        let prctl_rc = unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) };
        if prctl_rc != 0 {
            return Err(Buck2AgentError::Io {
                context: "prctl(PR_SET_CHILD_SUBREAPER, 1)".to_owned(),
                source: io::Error::last_os_error(),
            });
        }

        // Step 4: Under `.recovery.lock` (`O_CLOEXEC`), inspect startup state ONLY ONCE at boot.
        let persistent_degraded = startup_reconcile_state(&config)?;

        // SAFETY: `getpid` is always safe.
        let agent_pid = unsafe { libc::getpid() };

        Ok(Arc::new(Self {
            config,
            agent_pid,
            spawner,
            _instance_lock_file: instance_lock_file,
            admission: AsyncMutex::new(AdmissionState {
                persistent_degraded,
                active_execs: HashMap::new(),
            }),
        }))
    }

    pub fn state_root(&self) -> &Path {
        &self.config.state_root
    }

    pub fn spawner_pid(&self) -> i32 {
        self.spawner.pid()
    }

    /// Builds the Axum HTTP router exposing `GET /health` and `POST /v1/exec`.
    pub fn router(self: Arc<Self>) -> Router {
        Router::new()
            .route("/health", get(handle_health))
            .route("/v1/exec", post(handle_exec))
            .with_state(self)
    }

    /// Checks whether the agent is currently degraded (in-memory or on-disk `.agent_degraded.json`).
    pub async fn degraded_record(&self) -> Option<AgentDegradedRecord> {
        let guard = self.admission.lock().await;
        if let Some(rec) = guard.persistent_degraded.clone() {
            return Some(rec);
        }
        drop(guard);
        read_degraded_file_if_present(&self.config.state_root)
    }

    /// Returns the current lifecycle phase of an active execution (useful for deterministic tests).
    pub async fn exec_lifecycle(&self, exec_id: &str) -> Option<ExecLifecycle> {
        let guard = self.admission.lock().await;
        guard.active_execs.get(exec_id).map(|e| e.lifecycle)
    }

    /// Triggers internal cancellation of an active execution (test-only helper for internal
    /// handshake-abort tests in `WK-09` without exposing external `/cancel` endpoints).
    #[cfg(test)]
    pub async fn trigger_internal_cancel(&self, exec_id: &str) -> bool {
        let mut guard = self.admission.lock().await;
        if let Some(entry) = guard.active_execs.get_mut(exec_id) {
            entry.aborted = true;
            if let Ok(mut go_w_guard) = entry.go_w.lock() {
                drop(go_w_guard.take());
            }
            let _ = entry.cancel_tx.send(true);
            return true;
        }
        false
    }

    /// Starts a validated execution and returns a bounded receiver of [`AgentExecEvent`]s.
    pub async fn start_exec(
        self: &Arc<Self>,
        request: AgentExecRequest,
    ) -> Result<mpsc::Receiver<AgentExecEvent>, (StatusCode, AgentErrorResponse)> {
        // 1. Validate request inputs before touching admission state or spawning.
        validate_exec_request(&request).map_err(|err| {
            (
                StatusCode::BAD_REQUEST,
                AgentErrorResponse {
                    code: "INVALID_REQUEST".to_owned(),
                    message: err.to_string(),
                },
            )
        })?;

        let resolved_bin = resolve_executable_path(&self.config.buck2_bin).map_err(|err| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                AgentErrorResponse {
                    code: "EXECUTOR_BINARY_UNAVAILABLE".to_owned(),
                    message: err.to_string(),
                },
            )
        })?;

        let state_home = self.config.state_root.join(&request.attempt_iso);
        let buck_out_iso = request.cwd.join("buck-out").join(&request.attempt_iso);

        let argv_cstrs = build_buck2_argv(&resolved_bin, &request.attempt_iso, &request.targets)
            .map_err(|err| {
                (
                    StatusCode::BAD_REQUEST,
                    AgentErrorResponse {
                        code: "INVALID_REQUEST".to_owned(),
                        message: err.to_string(),
                    },
                )
            })?;
        let envp_cstrs = build_buck2_env(
            &state_home,
            &request.exec_id,
            &request.attempt_iso,
            &self.config.state_root,
        )
        .map_err(|err| {
            (
                StatusCode::BAD_REQUEST,
                AgentErrorResponse {
                    code: "INVALID_REQUEST".to_owned(),
                    message: err.to_string(),
                },
            )
        })?;

        // 2. Lock #1: verify not degraded and reserve `exec_id` in `ReservedSpawning`.
        let go_w_slot = Arc::new(StdMutex::new(None));
        let (cancel_tx, cancel_rx) = watch::channel(false);
        {
            let mut adm = self.admission.lock().await;
            if let Some(ref degraded) = adm.persistent_degraded {
                return Err((
                    StatusCode::SERVICE_UNAVAILABLE,
                    AgentErrorResponse {
                        code: "AGENT_DEGRADED".to_owned(),
                        message: format!("agent is degraded: {}", degraded.reason),
                    },
                ));
            }
            if let Some(disk_degraded) = read_degraded_file_if_present(&self.config.state_root) {
                adm.persistent_degraded = Some(disk_degraded.clone());
                return Err((
                    StatusCode::SERVICE_UNAVAILABLE,
                    AgentErrorResponse {
                        code: "AGENT_DEGRADED".to_owned(),
                        message: format!("agent is degraded: {}", disk_degraded.reason),
                    },
                ));
            }
            if adm.active_execs.contains_key(&request.exec_id) {
                return Err((
                    StatusCode::CONFLICT,
                    AgentErrorResponse {
                        code: "DUPLICATE_EXEC_ID".to_owned(),
                        message: format!("exec_id '{}' is already active", request.exec_id),
                    },
                ));
            }
            if adm
                .active_execs
                .values()
                .any(|entry| entry.attempt_iso == request.attempt_iso)
            {
                return Err((
                    StatusCode::CONFLICT,
                    AgentErrorResponse {
                        code: "DUPLICATE_ATTEMPT_ISO".to_owned(),
                        message: format!(
                            "attempt_iso '{}' is already active in another execution",
                            request.attempt_iso
                        ),
                    },
                ));
            }
            adm.active_execs.insert(
                request.exec_id.clone(),
                ActiveExecEntry {
                    attempt_iso: request.attempt_iso.clone(),
                    lifecycle: ExecLifecycle::ReservedSpawning,
                    aborted: false,
                    go_w: Arc::clone(&go_w_slot),
                    cancel_tx,
                },
            );
        }

        // 3. Persist `.inflight_execs/<exec_id>.json` in `"spawning"` state and create `HOME` dir.
        let inflight_path = inflight_exec_path(&self.config.state_root, &request.exec_id);
        let spawning_record = InflightExecRecord {
            schema_version: INFLIGHT_EXEC_SCHEMA_VERSION,
            exec_id: request.exec_id.clone(),
            attempt_iso: request.attempt_iso.clone(),
            cwd: request.cwd.to_string_lossy().into_owned(),
            state: "spawning".to_owned(),
            pgid: None,
            leader_start_ticks: None,
            recorded_at_utc: now_rfc3339_utc(),
        };
        if let Err(err) = persist_inflight_record(&inflight_path, &spawning_record) {
            self.remove_active_exec(&request.exec_id).await;
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                AgentErrorResponse {
                    code: "INFLIGHT_PERSIST_FAILED".to_owned(),
                    message: err.to_string(),
                },
            ));
        }

        if let Err(err) = fs::create_dir_all(&state_home) {
            let _ = remove_file_and_fsync_parent(&inflight_path);
            self.remove_active_exec(&request.exec_id).await;
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                AgentErrorResponse {
                    code: "HOME_DIR_CREATE_FAILED".to_owned(),
                    message: format!("failed to create '{}': {err}", state_home.display()),
                },
            ));
        }

        let (tx, rx) = mpsc::channel(NDJSON_CHANNEL_CAPACITY);
        let agent = Arc::clone(self);
        tokio::spawn(async move {
            agent
                .run_reserved_exec(
                    request,
                    resolved_bin,
                    argv_cstrs,
                    envp_cstrs,
                    state_home,
                    buck_out_iso,
                    inflight_path,
                    go_w_slot,
                    cancel_rx,
                    tx,
                )
                .await;
        });

        Ok(rx)
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_reserved_exec(
        self: Arc<Self>,
        request: AgentExecRequest,
        resolved_bin: PathBuf,
        argv_cstrs: Vec<CString>,
        envp_cstrs: Vec<CString>,
        state_home: PathBuf,
        buck_out_iso: PathBuf,
        inflight_path: PathBuf,
        go_w_slot: Arc<StdMutex<Option<OwnedFd>>>,
        mut cancel_rx: watch::Receiver<bool>,
        tx: mpsc::Sender<AgentExecEvent>,
    ) {
        let preserved_paths = vec![
            buck_out_iso.to_string_lossy().into_owned(),
            state_home.to_string_lossy().into_owned(),
            inflight_path.to_string_lossy().into_owned(),
        ];

        // Create the 5 O_CLOEXEC pipes.
        let pipes = match create_exec_pipes() {
            Ok(p) => p,
            Err(err) => {
                let reason = format!("failed creating execution pipes: {err}");
                self.degrade_and_emit_failure(
                    &request.exec_id,
                    &reason,
                    preserved_paths,
                    None,
                    &tx,
                )
                .await;
                return;
            }
        };

        // Install go_w into the shared slot so internal cancel/timeout can close it immediately.
        if let Ok(mut slot) = go_w_slot.lock() {
            *slot = Some(pipes.go_w);
        }

        #[cfg_attr(not(test), allow(unused_mut))]
        let mut flags = 0u32;
        #[cfg_attr(not(test), allow(unused_mut))]
        let mut passed_fds = vec![
            pipes.go_r,
            pipes.err_w,
            pipes.rdy_w,
            pipes.out_w,
            pipes.eo_w,
        ];

        #[cfg(test)]
        if let Some(ref hooks) = self.config.test_hooks {
            if let Ok(mut g) = hooks.m_pre_exit_gate.lock()
                && let Some((mn_w, mr_r)) = g.take()
            {
                flags |= SPAWN_FLAG_TEST_M_GATE;
                passed_fds.push(mn_w);
                passed_fds.push(mr_r);
            }
            if let Ok(mut g) = hooks.pre_setpgid_gate.lock()
                && let Some((notify_w, release_r)) = g.take()
            {
                flags |= SPAWN_FLAG_TEST_PRE_SETPGID_GATE;
                passed_fds.push(notify_w);
                passed_fds.push(release_r);
            }
        }

        let handshake_deadline = Instant::now() + self.config.handshake_timeout;

        // Stage 1 -> Stage 2: send to PreLockSpawner and await `child_pid` (only replied after
        // spawner finishes `waitpid(M, 0)`). NEVER treat ESRCH as stopped here.
        let child_pid = match self
            .spawner
            .request_spawn(
                flags,
                &request.cwd,
                &resolved_bin,
                &argv_cstrs,
                &envp_cstrs,
                passed_fds,
                self.config.handshake_timeout,
                &mut cancel_rx,
            )
            .await
        {
            Ok(pid) => pid,
            Err(spawn_err) => {
                close_go_w_slot(&go_w_slot);
                let reason = format!(
                    "spawn failed or timed out in ReservedSpawning (ESRCH forbidden before handshake): {spawn_err}"
                );
                self.degrade_and_emit_failure(
                    &request.exec_id,
                    &reason,
                    preserved_paths,
                    None,
                    &tx,
                )
                .await;
                return;
            }
        };

        // Transition ReservedSpawning -> HandshakePending { child_pid }.
        {
            let mut adm = self.admission.lock().await;
            if let Some(entry) = adm.active_execs.get_mut(&request.exec_id) {
                entry.lifecycle = ExecLifecycle::HandshakePending { child_pid };
                if entry.aborted {
                    drop(adm);
                    close_go_w_slot(&go_w_slot);
                    self.degrade_and_emit_failure(
                        &request.exec_id,
                        "execution aborted in HandshakePending (ESRCH forbidden before handshake)",
                        preserved_paths,
                        None,
                        &tx,
                    )
                    .await;
                    return;
                }
            }
        }

        // Complete two-phase handshake within remaining `handshake_timeout`:
        // (i) read 'P' from `rdy_r` proving `child` called `setpgid(0, 0)`,
        // (ii) verify `/proc/<child_pid>/stat` has `ppid == agent_pid && pgrp == child_pid`.
        // NEVER treat `kill(-child_pid, 0) == ESRCH` as stopped prior to handshake completion.
        let rdy_afd = match make_async_fd(pipes.rdy_r) {
            Ok(afd) => afd,
            Err(err) => {
                close_go_w_slot(&go_w_slot);
                let reason = format!("failed registering rdy_r: {err}");
                self.degrade_and_emit_failure(
                    &request.exec_id,
                    &reason,
                    preserved_paths,
                    None,
                    &tx,
                )
                .await;
                return;
            }
        };

        let rdy_result = wait_for_ready_p(&rdy_afd, handshake_deadline, &mut cancel_rx).await;
        drop(rdy_afd);
        if let Err(reason) = rdy_result {
            close_go_w_slot(&go_w_slot);
            self.degrade_and_emit_failure(
                &request.exec_id,
                &format!("handshake failed before 'P' confirmation (ESRCH forbidden): {reason}"),
                preserved_paths,
                None,
                &tx,
            )
            .await;
            return;
        }

        let leader_start_ticks = match wait_for_adoption_and_pgid(
            child_pid,
            self.agent_pid,
            handshake_deadline,
            &mut cancel_rx,
        )
        .await
        {
            Ok(ticks) => ticks,
            Err(reason) => {
                close_go_w_slot(&go_w_slot);
                self.degrade_and_emit_failure(
                    &request.exec_id,
                    &format!(
                        "adoption/PGID verification failed in HandshakePending (ESRCH forbidden): {reason}"
                    ),
                    preserved_paths,
                    None,
                    &tx,
                )
                .await;
                return;
            }
        };

        let pgid = child_pid;

        // Transition HandshakePending -> WaitingGate { pgid }.
        {
            let mut adm = self.admission.lock().await;
            if let Some(entry) = adm.active_execs.get_mut(&request.exec_id) {
                if entry.aborted {
                    drop(adm);
                    close_go_w_slot(&go_w_slot);
                    self.degrade_and_emit_failure(
                        &request.exec_id,
                        "execution aborted before entering WaitingGate",
                        preserved_paths,
                        None,
                        &tx,
                    )
                    .await;
                    return;
                }
                entry.lifecycle = ExecLifecycle::WaitingGate { pgid };
            }
        }

        // Persist `.inflight_execs/<exec_id>.json` with `state = "running"`, `pgid`, and
        // `leader_start_ticks` BEFORE releasing `'G'`.
        let running_record = InflightExecRecord {
            schema_version: INFLIGHT_EXEC_SCHEMA_VERSION,
            exec_id: request.exec_id.clone(),
            attempt_iso: request.attempt_iso.clone(),
            cwd: request.cwd.to_string_lossy().into_owned(),
            state: "running".to_owned(),
            pgid: Some(pgid),
            leader_start_ticks: Some(leader_start_ticks),
            recorded_at_utc: now_rfc3339_utc(),
        };
        if let Err(err) = persist_inflight_record(&inflight_path, &running_record) {
            close_go_w_slot(&go_w_slot);
            self.degrade_and_emit_failure(
                &request.exec_id,
                &format!("failed persisting running inflight record: {err}"),
                preserved_paths,
                None,
                &tx,
            )
            .await;
            return;
        }

        // Lock #3: re-verify not aborted & not degraded, write `'G'` to `go_w`, close `go_w`,
        // transition to `Running { pgid }`.
        let go_sent_at = {
            let mut adm = self.admission.lock().await;
            let degraded_now = adm.persistent_degraded.is_some();
            let aborted_now = adm
                .active_execs
                .get(&request.exec_id)
                .map(|e| e.aborted)
                .unwrap_or(true);
            if degraded_now || aborted_now {
                drop(adm);
                close_go_w_slot(&go_w_slot);
                self.degrade_and_emit_failure(
                    &request.exec_id,
                    "execution aborted or degraded at Lock #3 before releasing 'G'",
                    preserved_paths,
                    None,
                    &tx,
                )
                .await;
                return;
            }
            let write_res = if let Ok(mut slot) = go_w_slot.lock() {
                if let Some(go_w_fd) = slot.take() {
                    let res = write_all_raw(go_w_fd.as_raw_fd(), b"G");
                    drop(go_w_fd);
                    res
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "go_w was already closed before releasing 'G'",
                    ))
                }
            } else {
                Err(io::Error::other("go_w mutex poisoned"))
            };
            if let Err(err) = write_res {
                drop(adm);
                self.degrade_and_emit_failure(
                    &request.exec_id,
                    &format!("failed writing 'G' to go_pipe: {err}"),
                    preserved_paths,
                    None,
                    &tx,
                )
                .await;
                return;
            }
            if let Some(entry) = adm.active_execs.get_mut(&request.exec_id) {
                entry.lifecycle = ExecLifecycle::Running { pgid };
            }
            Instant::now()
        };

        // Read `err_r` for bounded EOF (proving FD_CLOEXEC closed `err_w` upon execve) or 4-byte
        // errno on chdir/execve failure.
        let err_afd = match make_async_fd(pipes.err_r) {
            Ok(afd) => afd,
            Err(err) => {
                self.degrade_and_emit_failure(
                    &request.exec_id,
                    &format!("failed registering err_r: {err}"),
                    preserved_paths,
                    None,
                    &tx,
                )
                .await;
                return;
            }
        };
        let exec_err = read_exec_err_pipe(&err_afd, self.config.exec_err_eof_timeout).await;
        drop(err_afd);
        #[cfg(test)]
        {
            let err_eof_ms = go_sent_at.elapsed().as_millis();
            if let Some(ref hooks) = self.config.test_hooks
                && let Ok(mut slot) = hooks.last_err_pipe_eof_ms.lock()
            {
                *slot = Some(err_eof_ms);
            }
        }
        #[cfg(not(test))]
        let _ = go_sent_at;

        let execve_error = match exec_err {
            Ok(None) => None,
            Ok(Some(errno_val)) => Some(io::Error::from_raw_os_error(errno_val)),
            Err(reason) => {
                self.degrade_and_emit_failure(
                    &request.exec_id,
                    &format!("err_pipe did not reach bounded EOF after 'G': {reason}"),
                    preserved_paths,
                    None,
                    &tx,
                )
                .await;
                return;
            }
        };

        // Concurrently stream stdout/stderr while monitoring the leader AND the ENTIRE process
        // group! Do NOT block on pipe EOF before starting the post-exit `waitpid(-pgid)` /
        // `kill(-pgid, 0) == ESRCH` timeout — otherwise a lingering descendant holding stdout or
        // stderr open would hang post-exit confirmation indefinitely.
        //
        // `pgid_esrch_tx` notifies the pump tasks once `ESRCH` is confirmed so they bound ONLY
        // `afd.readable()` waiting for pipe EOF (catching any leaked write end) without EVER
        // timing out downstream consumer backpressure on `tx.send(ev).await`.
        let (pgid_esrch_tx, pgid_esrch_rx_out) = watch::channel(false);
        let pgid_esrch_rx_err = pgid_esrch_rx_out.clone();
        let out_afd = make_async_fd(pipes.out_r);
        let eo_afd = make_async_fd(pipes.eo_r);
        let (out_task, err_task) = match (out_afd, eo_afd) {
            (Ok(out_afd), Ok(eo_afd)) => {
                let tx_out = tx.clone();
                let tx_err = tx.clone();
                let out_task = tokio::spawn(async move {
                    pump_pipe_to_events(out_afd, true, tx_out, pgid_esrch_rx_out).await
                });
                let err_task = tokio::spawn(async move {
                    pump_pipe_to_events(eo_afd, false, tx_err, pgid_esrch_rx_err).await
                });
                (out_task, err_task)
            }
            (Err(err), _) | (_, Err(err)) => {
                self.degrade_and_emit_failure(
                    &request.exec_id,
                    &format!("failed registering stdout/stderr pipes: {err}"),
                    preserved_paths,
                    None,
                    &tx,
                )
                .await;
                return;
            }
        };

        // Wait for leader exit and then within bounded `post_exit_pgid_timeout` confirm
        // `waitpid(-pgid, WNOHANG) == ECHILD` AND `kill(-pgid, 0) == ESRCH`.
        let pgid_exit =
            wait_for_leader_then_pgid_esrch(child_pid, pgid, self.config.post_exit_pgid_timeout)
                .await;

        let exit_code = match pgid_exit {
            Ok(code) => {
                // Process group is confirmed ESRCH so all pipe write ends in `-pgid` are closed.
                // Notify pump tasks so they enforce bounded pipe-EOF checks while still respecting
                // arbitrary downstream consumer backpressure, and join BOTH tasks to completion so
                // zero output can ever arrive after `Exit`.
                let _ = pgid_esrch_tx.send(true);
                #[cfg(test)]
                if let Some(ref hooks) = self.config.test_hooks
                    && let Some(ref notify) = hooks.pgid_esrch_notified
                {
                    notify.notify_waiters();
                }
                let (out_join, err_join) = tokio::join!(out_task, err_task);
                let mut pipe_eof_errs = Vec::new();
                match out_join {
                    Ok(Ok(())) => {}
                    Ok(Err(msg)) => pipe_eof_errs.push(format!("stdout: {msg}")),
                    Err(join_err) => pipe_eof_errs.push(format!("stdout task failed: {join_err}")),
                }
                match err_join {
                    Ok(Ok(())) => {}
                    Ok(Err(msg)) => pipe_eof_errs.push(format!("stderr: {msg}")),
                    Err(join_err) => pipe_eof_errs.push(format!("stderr task failed: {join_err}")),
                }
                if !pipe_eof_errs.is_empty() {
                    self.degrade_and_emit_failure(
                        &request.exec_id,
                        &format!(
                            "pipes did not reach EOF after pgid ESRCH (leaked pipe write end): {}",
                            pipe_eof_errs.join("; ")
                        ),
                        preserved_paths,
                        code,
                        &tx,
                    )
                    .await;
                    return;
                }
                code
            }
            Err(reason) => {
                // Abort AND await both pump tasks before emitting terminal `Exit` so zero output
                // chunks can ever be sent after `Exit`.
                out_task.abort();
                err_task.abort();
                let _ = out_task.await;
                let _ = err_task.await;
                self.degrade_and_emit_failure(
                    &request.exec_id,
                    &format!(
                        "post-exit process group stop confirmation failed for pgid {pgid}: {reason}"
                    ),
                    preserved_paths,
                    None,
                    &tx,
                )
                .await;
                return;
            }
        };

        // Dual-directory post-exit cleanup:
        // 1) `<cwd>/buck-out/<attempt_iso>`
        // 2) `<state_root>/<attempt_iso>`
        // Failure in EITHER directory MUST persist `.agent_degraded.json`, preserve inflight/state,
        // emit `exit { success: false, cleanup_ok: false, cleanup_error }`, and permanently enter
        // `AgentDegraded` across restarts.
        let mut cleanup_errors = Vec::new();
        #[cfg(test)]
        let fail_buck_out = self
            .config
            .test_hooks
            .as_ref()
            .is_some_and(|h| h.fail_buck_out_cleanup);
        #[cfg(not(test))]
        let fail_buck_out = false;
        #[cfg(test)]
        let fail_state_home = self
            .config
            .test_hooks
            .as_ref()
            .is_some_and(|h| h.fail_state_home_cleanup);
        #[cfg(not(test))]
        let fail_state_home = false;

        if fail_buck_out {
            cleanup_errors.push(format!(
                "injected cleanup failure removing buck-out dir '{}'",
                buck_out_iso.display()
            ));
        } else if let Err(err) = remove_dir_if_exists(&buck_out_iso) {
            cleanup_errors.push(format!(
                "failed removing buck-out dir '{}': {err}",
                buck_out_iso.display()
            ));
        }

        if fail_state_home {
            cleanup_errors.push(format!(
                "injected cleanup failure removing state home dir '{}'",
                state_home.display()
            ));
        } else if let Err(err) = remove_dir_if_exists(&state_home) {
            cleanup_errors.push(format!(
                "failed removing state home dir '{}': {err}",
                state_home.display()
            ));
        }

        if !cleanup_errors.is_empty() {
            let reason = cleanup_errors.join("; ");
            self.degrade_and_emit_failure(
                &request.exec_id,
                &reason,
                preserved_paths,
                exit_code,
                &tx,
            )
            .await;
            return;
        }

        // Both directories cleaned cleanly: now remove `.inflight_execs/<exec_id>.json`.
        if let Err(err) = remove_file_and_fsync_parent(&inflight_path) {
            let reason = format!(
                "failed removing inflight marker '{}': {err}",
                inflight_path.display()
            );
            self.degrade_and_emit_failure(
                &request.exec_id,
                &reason,
                preserved_paths,
                exit_code,
                &tx,
            )
            .await;
            return;
        }

        self.remove_active_exec(&request.exec_id).await;

        let success = execve_error.is_none() && exit_code == Some(0);
        if let Some(err) = execve_error {
            let _ = tx
                .send(AgentExecEvent::Stderr {
                    data: format!("buck2-agent execve failed: {err}\n"),
                })
                .await;
        }
        let _ = tx
            .send(AgentExecEvent::Exit {
                success,
                exit_code,
                cleanup_ok: true,
                cleanup_error: None,
            })
            .await;
    }

    async fn remove_active_exec(&self, exec_id: &str) {
        let mut adm = self.admission.lock().await;
        adm.active_execs.remove(exec_id);
    }

    async fn degrade_and_emit_failure(
        &self,
        exec_id: &str,
        reason: &str,
        preserved_paths: Vec<String>,
        exit_code: Option<i32>,
        tx: &mpsc::Sender<AgentExecEvent>,
    ) {
        let record = AgentDegradedRecord {
            schema_version: AGENT_DEGRADED_SCHEMA_VERSION,
            reason: reason.to_owned(),
            preserved_paths,
            recorded_at_utc: now_rfc3339_utc(),
        };
        {
            let mut adm = self.admission.lock().await;
            let _ = persist_degraded_record_under_recovery_lock(&self.config.state_root, &record);
            adm.persistent_degraded = Some(record);
            adm.active_execs.remove(exec_id);
        }
        let _ = tx
            .send(AgentExecEvent::Exit {
                success: false,
                exit_code,
                cleanup_ok: false,
                cleanup_error: Some(reason.to_owned()),
            })
            .await;
    }
}

async fn handle_health(State(agent): State<Arc<Buck2Agent>>) -> Response {
    if let Some(degraded) = agent.degraded_record().await {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(AgentHealthResponse {
                status: "degraded".to_owned(),
                reason: Some(degraded.reason),
            }),
        )
            .into_response();
    }
    (
        StatusCode::OK,
        Json(AgentHealthResponse {
            status: "ok".to_owned(),
            reason: None,
        }),
    )
        .into_response()
}

async fn handle_exec(
    State(agent): State<Arc<Buck2Agent>>,
    Json(request): Json<AgentExecRequest>,
) -> Response {
    let rx = match agent.start_exec(request).await {
        Ok(rx) => rx,
        Err((status, err)) => return (status, Json(err)).into_response(),
    };

    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        let ev = rx.recv().await?;
        let line = match serde_json::to_string(&ev) {
            Ok(mut s) => {
                s.push('\n');
                Ok::<_, io::Error>(bytes::Bytes::from(s))
            }
            Err(err) => Err(io::Error::other(err.to_string())),
        };
        Some((line, rx))
    });

    let mut resp = Response::new(Body::from_stream(stream));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-ndjson"),
    );
    resp
}

fn validate_exec_request(req: &AgentExecRequest) -> Result<(), Buck2AgentError> {
    validate_exec_id(&req.exec_id)?;
    validate_attempt_iso(&req.attempt_iso)?;
    let _ = validate_cwd(&req.cwd)?;
    if req.targets.is_empty() {
        return Err(Buck2AgentError::InvalidRequest {
            reason: "targets must not be empty".to_owned(),
        });
    }
    if req.targets.len() > SPAWN_MAX_ARGS.saturating_sub(16) {
        return Err(Buck2AgentError::InvalidRequest {
            reason: "too many targets in request".to_owned(),
        });
    }
    for target in &req.targets {
        validate_worker_target(target)?;
    }
    Ok(())
}

fn resolve_executable_path(bin: &Path) -> Result<PathBuf, Buck2AgentError> {
    if bin.as_os_str().is_empty() {
        return Err(Buck2AgentError::InvalidRequest {
            reason: "buck2_bin path must not be empty".to_owned(),
        });
    }
    if bin.as_os_str().as_bytes().contains(&0) {
        return Err(Buck2AgentError::InvalidRequest {
            reason: "buck2_bin contains interior NUL byte".to_owned(),
        });
    }
    if bin.components().count() > 1 || bin.is_absolute() {
        return Ok(bin.to_path_buf());
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(bin);
            if let Ok(meta) = fs::metadata(&candidate)
                && meta.is_file()
                && (meta.permissions().mode() & 0o111) != 0
            {
                return Ok(candidate);
            }
        }
    }
    Ok(bin.to_path_buf())
}

fn build_buck2_argv(
    resolved_bin: &Path,
    attempt_iso: &str,
    targets: &[String],
) -> Result<Vec<CString>, Buck2AgentError> {
    let mut args = Vec::with_capacity(7 + targets.len());
    args.push(path_to_cstring(resolved_bin, "buck2_bin")?);
    args.push(str_to_cstring("--isolation-dir", "arg")?);
    args.push(str_to_cstring(attempt_iso, "attempt_iso")?);
    args.push(str_to_cstring("build", "arg")?);
    args.push(str_to_cstring("--no-buckd", "arg")?);
    args.push(str_to_cstring("--console=simple", "arg")?);
    args.push(str_to_cstring("--", "arg")?);
    for t in targets {
        args.push(str_to_cstring(t, "target")?);
    }
    Ok(args)
}

fn build_buck2_env(
    state_home: &Path,
    exec_id: &str,
    attempt_iso: &str,
    state_root: &Path,
) -> Result<Vec<CString>, Buck2AgentError> {
    let mut envs = Vec::with_capacity(12);
    for key in ["PATH", "LANG", "LC_ALL", "TZ", "USER", "LOGNAME", "TMPDIR"] {
        if let Some(val) = std::env::var_os(key) {
            let mut combined = Vec::with_capacity(key.len() + 1 + val.as_bytes().len());
            combined.extend_from_slice(key.as_bytes());
            combined.push(b'=');
            combined.extend_from_slice(val.as_bytes());
            if let Ok(cstr) = CString::new(combined) {
                envs.push(cstr);
            }
        }
    }
    envs.push(kv_path_cstring("HOME", state_home)?);
    envs.push(kv_str_cstring("ORION_EXEC_ID", exec_id)?);
    envs.push(kv_str_cstring("ORION_ATTEMPT_ISO", attempt_iso)?);
    envs.push(kv_path_cstring("ORION_STATE_ROOT", state_root)?);
    Ok(envs)
}

fn path_to_cstring(p: &Path, label: &str) -> Result<CString, Buck2AgentError> {
    CString::new(p.as_os_str().as_bytes()).map_err(|_| Buck2AgentError::InvalidRequest {
        reason: format!("{label} contains interior NUL byte"),
    })
}

fn str_to_cstring(s: &str, label: &str) -> Result<CString, Buck2AgentError> {
    CString::new(s.as_bytes()).map_err(|_| Buck2AgentError::InvalidRequest {
        reason: format!("{label} contains interior NUL byte"),
    })
}

fn kv_str_cstring(k: &str, v: &str) -> Result<CString, Buck2AgentError> {
    let mut buf = Vec::with_capacity(k.len() + 1 + v.len());
    buf.extend_from_slice(k.as_bytes());
    buf.push(b'=');
    buf.extend_from_slice(v.as_bytes());
    CString::new(buf).map_err(|_| Buck2AgentError::InvalidRequest {
        reason: format!("env {k} contains interior NUL byte"),
    })
}

fn kv_path_cstring(k: &str, v: &Path) -> Result<CString, Buck2AgentError> {
    let mut buf = Vec::with_capacity(k.len() + 1 + v.as_os_str().as_bytes().len());
    buf.extend_from_slice(k.as_bytes());
    buf.push(b'=');
    buf.extend_from_slice(v.as_os_str().as_bytes());
    CString::new(buf).map_err(|_| Buck2AgentError::InvalidRequest {
        reason: format!("env {k} contains interior NUL byte"),
    })
}

// ---------------------------------------------------------------------------
// Startup state conversion & atomic persistence helpers
// ---------------------------------------------------------------------------

fn acquire_nonblocking_lock_cloexec(path: &Path) -> Result<File, Buck2AgentError> {
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .custom_flags(libc::O_CLOEXEC)
        .mode(0o600)
        .open(path)
        .map_err(|source| Buck2AgentError::Io {
            context: format!("open instance lock '{}'", path.display()),
            source,
        })?;
    // SAFETY: `file` is a valid open descriptor.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EWOULDBLOCK) || err.raw_os_error() == Some(libc::EAGAIN)
        {
            return Err(Buck2AgentError::InstanceLockHeld {
                path: path.to_path_buf(),
            });
        }
        return Err(Buck2AgentError::Io {
            context: format!("flock(LOCK_EX | LOCK_NB) on '{}'", path.display()),
            source: err,
        });
    }
    Ok(file)
}

fn acquire_blocking_recovery_lock_cloexec(state_root: &Path) -> Result<File, Buck2AgentError> {
    let lock_path = state_root.join(AGENT_RECOVERY_LOCK_FILE);
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .custom_flags(libc::O_CLOEXEC)
        .mode(0o600)
        .open(&lock_path)
        .map_err(|source| Buck2AgentError::Io {
            context: format!("open recovery lock '{}'", lock_path.display()),
            source,
        })?;
    loop {
        // SAFETY: `file` is a valid open descriptor.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc == 0 {
            return Ok(file);
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(Buck2AgentError::Io {
            context: format!("flock(LOCK_EX) on '{}'", lock_path.display()),
            source: err,
        });
    }
}

fn startup_reconcile_state(
    config: &Buck2AgentConfig,
) -> Result<Option<AgentDegradedRecord>, Buck2AgentError> {
    let _recovery_lock = acquire_blocking_recovery_lock_cloexec(&config.state_root)?;

    // 1. Existing `.agent_degraded.json` -> stay degraded across restarts (`503`).
    if let Some(existing) = read_degraded_file_if_present(&config.state_root) {
        return Ok(Some(existing));
    }

    // 2. Leftover `.inflight_execs/*` from a previous crashed run -> convert to
    //    `.agent_degraded.json` ONLY at startup and preserve everything.
    let inflight_dir = config.state_root.join(INFLIGHT_EXECS_DIR);
    if inflight_dir.exists() {
        match fs::read_dir(&inflight_dir) {
            Ok(iter) => {
                let mut leftover = Vec::new();
                for entry in iter {
                    match entry {
                        Ok(e) => leftover.push(e.path().to_string_lossy().into_owned()),
                        Err(err) => {
                            let rec = AgentDegradedRecord {
                                schema_version: AGENT_DEGRADED_SCHEMA_VERSION,
                                reason: format!(
                                    "failed reading startup .inflight_execs entry: {err}"
                                ),
                                preserved_paths: vec![inflight_dir.to_string_lossy().into_owned()],
                                recorded_at_utc: now_rfc3339_utc(),
                            };
                            persist_degraded_record_locked(&config.state_root, &rec)?;
                            return Ok(Some(rec));
                        }
                    }
                }
                if !leftover.is_empty() {
                    leftover.sort();
                    let rec = AgentDegradedRecord {
                        schema_version: AGENT_DEGRADED_SCHEMA_VERSION,
                        reason: format!(
                            "startup found {} leftover inflight execution marker(s) from previous run",
                            leftover.len()
                        ),
                        preserved_paths: leftover,
                        recorded_at_utc: now_rfc3339_utc(),
                    };
                    persist_degraded_record_locked(&config.state_root, &rec)?;
                    return Ok(Some(rec));
                }
            }
            Err(err) => {
                let rec = AgentDegradedRecord {
                    schema_version: AGENT_DEGRADED_SCHEMA_VERSION,
                    reason: format!("failed inspecting startup .inflight_execs: {err}"),
                    preserved_paths: vec![inflight_dir.to_string_lossy().into_owned()],
                    recorded_at_utc: now_rfc3339_utc(),
                };
                persist_degraded_record_locked(&config.state_root, &rec)?;
                return Ok(Some(rec));
            }
        }
    }

    // 3. Clean startup: remove orphan entries in `<state_root>/*` except reserved control files.
    #[cfg(test)]
    let fail_orphan = config
        .test_hooks
        .as_ref()
        .is_some_and(|h| h.fail_orphan_cleanup);
    #[cfg(not(test))]
    let fail_orphan = false;

    let entries = match fs::read_dir(&config.state_root) {
        Ok(it) => it,
        Err(err) => {
            let rec = AgentDegradedRecord {
                schema_version: AGENT_DEGRADED_SCHEMA_VERSION,
                reason: format!("failed scanning state_root for orphan cleanup: {err}"),
                preserved_paths: vec![config.state_root.to_string_lossy().into_owned()],
                recorded_at_utc: now_rfc3339_utc(),
            };
            persist_degraded_record_locked(&config.state_root, &rec)?;
            return Ok(Some(rec));
        }
    };

    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(err) => {
                let rec = AgentDegradedRecord {
                    schema_version: AGENT_DEGRADED_SCHEMA_VERSION,
                    reason: format!("failed reading state_root entry during orphan cleanup: {err}"),
                    preserved_paths: vec![config.state_root.to_string_lossy().into_owned()],
                    recorded_at_utc: now_rfc3339_utc(),
                };
                persist_degraded_record_locked(&config.state_root, &rec)?;
                return Ok(Some(rec));
            }
        };
        let name = entry.file_name();
        if is_reserved_control_name(&name) {
            continue;
        }
        let path = entry.path();
        let remove_res = if fail_orphan {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "injected orphan cleanup failure",
            ))
        } else {
            remove_path_any(&path)
        };
        if let Err(err) = remove_res {
            let rec = AgentDegradedRecord {
                schema_version: AGENT_DEGRADED_SCHEMA_VERSION,
                reason: format!(
                    "startup orphan cleanup failed for '{}': {err}",
                    path.display()
                ),
                preserved_paths: vec![path.to_string_lossy().into_owned()],
                recorded_at_utc: now_rfc3339_utc(),
            };
            persist_degraded_record_locked(&config.state_root, &rec)?;
            return Ok(Some(rec));
        }
    }

    Ok(None)
}

fn is_reserved_control_name(name: &OsStr) -> bool {
    let Some(s) = name.to_str() else {
        return false;
    };
    RESERVED_STATE_CONTROL_FILES.contains(&s)
}

fn read_degraded_file_if_present(state_root: &Path) -> Option<AgentDegradedRecord> {
    let path = state_root.join(AGENT_DEGRADED_FILE);
    match fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice::<AgentDegradedRecord>(&bytes) {
            Ok(rec)
                if rec.schema_version == AGENT_DEGRADED_SCHEMA_VERSION
                    && !rec.reason.trim().is_empty() =>
            {
                Some(rec)
            }
            Ok(_) => Some(AgentDegradedRecord {
                schema_version: AGENT_DEGRADED_SCHEMA_VERSION,
                reason: format!(
                    "invalid .agent_degraded.json schema at '{}'",
                    path.display()
                ),
                preserved_paths: vec![path.to_string_lossy().into_owned()],
                recorded_at_utc: now_rfc3339_utc(),
            }),
            Err(err) => Some(AgentDegradedRecord {
                schema_version: AGENT_DEGRADED_SCHEMA_VERSION,
                reason: format!(
                    "corrupt .agent_degraded.json at '{}': {err}",
                    path.display()
                ),
                preserved_paths: vec![path.to_string_lossy().into_owned()],
                recorded_at_utc: now_rfc3339_utc(),
            }),
        },
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => Some(AgentDegradedRecord {
            schema_version: AGENT_DEGRADED_SCHEMA_VERSION,
            reason: format!(
                "unreadable .agent_degraded.json at '{}': {err}",
                path.display()
            ),
            preserved_paths: vec![path.to_string_lossy().into_owned()],
            recorded_at_utc: now_rfc3339_utc(),
        }),
    }
}

fn persist_degraded_record_under_recovery_lock(
    state_root: &Path,
    record: &AgentDegradedRecord,
) -> Result<(), Buck2AgentError> {
    let _recovery_lock = acquire_blocking_recovery_lock_cloexec(state_root)?;
    persist_degraded_record_locked(state_root, record)
}

fn persist_degraded_record_locked(
    state_root: &Path,
    record: &AgentDegradedRecord,
) -> Result<(), Buck2AgentError> {
    let path = state_root.join(AGENT_DEGRADED_FILE);
    let payload = serde_json::to_vec_pretty(record).map_err(|err| Buck2AgentError::Io {
        context: "serialize .agent_degraded.json".to_owned(),
        source: io::Error::other(err.to_string()),
    })?;
    atomic_write_and_fsync(&path, &payload)
}

fn inflight_exec_path(state_root: &Path, exec_id: &str) -> PathBuf {
    state_root
        .join(INFLIGHT_EXECS_DIR)
        .join(format!("{exec_id}.json"))
}

fn persist_inflight_record(
    path: &Path,
    record: &InflightExecRecord,
) -> Result<(), Buck2AgentError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| Buck2AgentError::Io {
            context: format!("create inflight dir '{}'", parent.display()),
            source,
        })?;
    }
    let payload = serde_json::to_vec_pretty(record).map_err(|err| Buck2AgentError::Io {
        context: format!("serialize inflight record '{}'", path.display()),
        source: io::Error::other(err.to_string()),
    })?;
    atomic_write_and_fsync(path, &payload)
}

fn atomic_write_and_fsync(path: &Path, payload: &[u8]) -> Result<(), Buck2AgentError> {
    let parent = path
        .parent()
        .ok_or_else(|| Buck2AgentError::InvalidRequest {
            reason: format!("path '{}' has no parent directory", path.display()),
        })?;
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".tmp-{}-{}-{}",
        std::process::id(),
        seq,
        path.file_name().and_then(|n| n.to_str()).unwrap_or("state")
    );
    let tmp_path = parent.join(tmp_name);
    {
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .custom_flags(libc::O_CLOEXEC)
            .mode(0o600)
            .open(&tmp_path)
            .map_err(|source| Buck2AgentError::Io {
                context: format!("create temp file '{}'", tmp_path.display()),
                source,
            })?;
        f.write_all(payload).map_err(|source| Buck2AgentError::Io {
            context: format!("write temp file '{}'", tmp_path.display()),
            source,
        })?;
        f.sync_all().map_err(|source| Buck2AgentError::Io {
            context: format!("fsync temp file '{}'", tmp_path.display()),
            source,
        })?;
    }
    fs::rename(&tmp_path, path).map_err(|source| {
        let _ = fs::remove_file(&tmp_path);
        Buck2AgentError::Io {
            context: format!("rename '{}' -> '{}'", tmp_path.display(), path.display()),
            source,
        }
    })?;
    fsync_dir(parent)?;
    Ok(())
}

fn remove_file_and_fsync_parent(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    }
    if let Some(parent) = path.parent() {
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_CLOEXEC)
            .open(parent)?;
        dir.sync_all()?;
    }
    Ok(())
}

fn fsync_dir(dir: &Path) -> Result<(), Buck2AgentError> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC)
        .open(dir)
        .map_err(|source| Buck2AgentError::Io {
            context: format!("open dir '{}' for fsync", dir.display()),
            source,
        })?;
    f.sync_all().map_err(|source| Buck2AgentError::Io {
        context: format!("fsync dir '{}'", dir.display()),
        source,
    })
}

fn remove_dir_if_exists(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_dir() {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn remove_path_any(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

fn now_rfc3339_utc() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

// ---------------------------------------------------------------------------
// Pipe & async FD helpers
// ---------------------------------------------------------------------------

struct ExecPipes {
    go_r: OwnedFd,
    go_w: OwnedFd,
    err_r: OwnedFd,
    err_w: OwnedFd,
    rdy_r: OwnedFd,
    rdy_w: OwnedFd,
    out_r: OwnedFd,
    out_w: OwnedFd,
    eo_r: OwnedFd,
    eo_w: OwnedFd,
}

fn create_cloexec_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: `fds` is a valid 2-element array.
    let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `pipe2` returned two newly opened owned descriptors.
    unsafe { Ok((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))) }
}

fn create_exec_pipes() -> io::Result<ExecPipes> {
    let (go_r, go_w) = create_cloexec_pipe()?;
    let (err_r, err_w) = create_cloexec_pipe()?;
    let (rdy_r, rdy_w) = create_cloexec_pipe()?;
    let (out_r, out_w) = create_cloexec_pipe()?;
    let (eo_r, eo_w) = create_cloexec_pipe()?;
    Ok(ExecPipes {
        go_r,
        go_w,
        err_r,
        err_w,
        rdy_r,
        rdy_w,
        out_r,
        out_w,
        eo_r,
        eo_w,
    })
}

fn close_go_w_slot(slot: &Arc<StdMutex<Option<OwnedFd>>>) {
    if let Ok(mut guard) = slot.lock() {
        drop(guard.take());
    }
}

fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: standard fcntl get/set flags on valid fd.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: setting O_NONBLOCK on valid fd.
    let rc = unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn make_async_fd(fd: OwnedFd) -> io::Result<AsyncFd<OwnedFd>> {
    set_nonblocking(fd.as_raw_fd())?;
    AsyncFd::new(fd)
}

fn write_all_raw(fd: RawFd, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        // SAFETY: `data` points to valid initialized bytes.
        let n = unsafe { libc::write(fd, data.as_ptr().cast::<libc::c_void>(), data.len()) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "write returned 0 bytes",
            ));
        }
        data = &data[n as usize..];
    }
    Ok(())
}

fn wait_read_one_byte_blocking(fd: RawFd, timeout: Duration) -> io::Result<Option<u8>> {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "timed out waiting for byte",
            ));
        }
        let ms = i32::try_from(remaining.as_millis()).unwrap_or(i32::MAX);
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: valid single pollfd.
        let rc = unsafe { libc::poll(&mut pfd, 1, ms) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if rc == 0 {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "poll timed out waiting for byte",
            ));
        }
        let mut b = 0u8;
        // SAFETY: `b` is a valid 1-byte buffer.
        let n = unsafe { libc::read(fd, (&mut b as *mut u8).cast::<libc::c_void>(), 1) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Ok(None);
        }
        return Ok(Some(b));
    }
}

async fn wait_cancelled(cancel_rx: &mut watch::Receiver<bool>) {
    if *cancel_rx.borrow() {
        return;
    }
    let _ = cancel_rx.wait_for(|&c| c).await;
}

async fn wait_for_ready_p(
    rdy_afd: &AsyncFd<OwnedFd>,
    deadline: Instant,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), String> {
    if *cancel_rx.borrow() {
        return Err("internal cancel triggered while waiting for 'P' on rdy_pipe".to_owned());
    }
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("handshake_timeout expired waiting for 'P' on rdy_pipe".to_owned());
        }
        let mut guard = tokio::select! {
            r = rdy_afd.readable() => r.map_err(|e| format!("rdy_r poll failed: {e}"))?,
            _ = sleep(remaining) => {
                return Err("handshake_timeout expired waiting for 'P' on rdy_pipe".to_owned());
            }
            _ = wait_cancelled(cancel_rx) => {
                return Err("internal cancel triggered while waiting for 'P' on rdy_pipe".to_owned());
            }
        };
        let mut b = 0u8;
        // SAFETY: `b` is a valid 1-byte buffer.
        let n = unsafe {
            libc::read(
                rdy_afd.as_raw_fd(),
                (&mut b as *mut u8).cast::<libc::c_void>(),
                1,
            )
        };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock {
                guard.clear_ready();
                continue;
            }
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("read(rdy_r) failed: {err}"));
        }
        if n == 0 {
            return Err("rdy_pipe reached EOF before child wrote 'P'".to_owned());
        }
        if b != b'P' {
            return Err(format!(
                "unexpected byte 0x{b:02x} on rdy_pipe (expected 'P')"
            ));
        }
        return Ok(());
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcStatInfo {
    pub state: char,
    pub ppid: i32,
    pub pgrp: i32,
    pub start_ticks: u64,
}

/// Parses `/proc/<pid>/stat`, properly handling spaces and nested parentheses inside `(comm)`.
pub fn parse_proc_stat(contents: &str) -> Result<ProcStatInfo, String> {
    let rparen = contents
        .rfind(')')
        .ok_or_else(|| "missing closing ')' in /proc/<pid>/stat".to_owned())?;
    let after = contents
        .get(rparen + 1..)
        .ok_or_else(|| "empty tail after ')' in /proc/<pid>/stat".to_owned())?
        .trim_start();
    let fields: Vec<&str> = after.split_whitespace().collect();
    // Fields after `)` are:
    // 0: state, 1: ppid, 2: pgrp, ..., 19: starttime (field #22 overall).
    if fields.len() < 20 {
        return Err(format!(
            "expected >= 20 fields after ')' in /proc/<pid>/stat, got {}",
            fields.len()
        ));
    }
    let state = fields[0]
        .chars()
        .next()
        .ok_or_else(|| "empty state field in /proc/<pid>/stat".to_owned())?;
    let ppid = fields[1]
        .parse::<i32>()
        .map_err(|e| format!("invalid ppid '{}': {e}", fields[1]))?;
    let pgrp = fields[2]
        .parse::<i32>()
        .map_err(|e| format!("invalid pgrp '{}': {e}", fields[2]))?;
    let start_ticks = fields[19]
        .parse::<u64>()
        .map_err(|e| format!("invalid starttime '{}': {e}", fields[19]))?;
    Ok(ProcStatInfo {
        state,
        ppid,
        pgrp,
        start_ticks,
    })
}

pub fn read_proc_stat(pid: i32) -> io::Result<ProcStatInfo> {
    let contents = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    parse_proc_stat(&contents).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

async fn wait_for_adoption_and_pgid(
    child_pid: i32,
    agent_pid: i32,
    deadline: Instant,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<u64, String> {
    if *cancel_rx.borrow() {
        return Err("internal cancel triggered during adoption/PGID verification".to_owned());
    }
    loop {
        // Non-blocking check whether child already exited prematurely.
        let mut status = 0 as libc::c_int;
        // SAFETY: valid waitpid call on our child pid.
        let waited = unsafe { libc::waitpid(child_pid, &mut status, libc::WNOHANG) };
        if waited == child_pid {
            return Err(format!(
                "child {child_pid} exited prematurely during adoption check (status={status})"
            ));
        }

        if let Ok(info) = read_proc_stat(child_pid)
            && info.ppid == agent_pid
            && info.pgrp == child_pid
        {
            return Ok(info.start_ticks);
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let diag = read_proc_stat(child_pid)
                .map(|i| format!("state={} ppid={} pgrp={}", i.state, i.ppid, i.pgrp))
                .unwrap_or_else(|e| format!("stat err: {e}"));
            return Err(format!(
                "timed out confirming ppid=={agent_pid} && pgrp=={child_pid} ({diag})"
            ));
        }
        let step = remaining.min(Duration::from_millis(5));
        tokio::select! {
            _ = sleep(step) => {}
            _ = wait_cancelled(cancel_rx) => {
                return Err("internal cancel triggered during adoption/PGID verification".to_owned());
            }
        }
    }
}

async fn read_exec_err_pipe(
    err_afd: &AsyncFd<OwnedFd>,
    timeout: Duration,
) -> Result<Option<i32>, String> {
    let deadline = Instant::now() + timeout;
    let mut buf = [0u8; 4];
    let mut offset = 0usize;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("timed out waiting for exec err_pipe EOF/errno".to_owned());
        }
        let mut guard = tokio::select! {
            r = err_afd.readable() => r.map_err(|e| format!("err_r poll error: {e}"))?,
            _ = sleep(remaining) => {
                return Err("timed out waiting for exec err_pipe EOF/errno".to_owned());
            }
        };
        // SAFETY: `buf[offset..]` is a valid writable slice.
        let n = unsafe {
            libc::read(
                err_afd.as_raw_fd(),
                buf[offset..].as_mut_ptr().cast::<libc::c_void>(),
                buf.len() - offset,
            )
        };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock {
                guard.clear_ready();
                continue;
            }
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("read(err_r) failed: {err}"));
        }
        if n == 0 {
            if offset == 0 {
                return Ok(None);
            }
            return Err(format!("truncated err_pipe payload ({offset} bytes)"));
        }
        offset += n as usize;
        if offset == 4 {
            return Ok(Some(i32::from_le_bytes(buf)));
        }
    }
}

const PIPE_EOF_AFTER_ESRCH_TIMEOUT: Duration = Duration::from_secs(2);

async fn pump_pipe_to_events(
    afd: AsyncFd<OwnedFd>,
    is_stdout: bool,
    tx: mpsc::Sender<AgentExecEvent>,
    mut pgid_esrch_rx: watch::Receiver<bool>,
) -> Result<(), &'static str> {
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];

    loop {
        // Wait for the kernel pipe to become readable (bytes available or EOF) and read one chunk.
        // The post-ESRCH deadline is created FRESH for each pipe-read attempt and discarded BEFORE
        // `tx.send(ev).await`, strictly excluding downstream consumer backpressure time from the
        // leaked-pipe-FD timeout.
        let mut read_esrch_deadline: Option<Instant> = if *pgid_esrch_rx.borrow() {
            Some(Instant::now() + PIPE_EOF_AFTER_ESRCH_TIMEOUT)
        } else {
            None
        };

        let n = loop {
            let mut guard = if let Some(deadline) = read_esrch_deadline {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err("pipe did not reach EOF after pgid ESRCH");
                }
                match tokio::time::timeout(remaining, afd.readable()).await {
                    Ok(Ok(g)) => g,
                    Ok(Err(_)) => return Ok(()),
                    Err(_) => return Err("pipe did not reach EOF after pgid ESRCH"),
                }
            } else {
                tokio::select! {
                    res = afd.readable() => match res {
                        Ok(g) => g,
                        Err(_) => return Ok(()),
                    },
                    changed = pgid_esrch_rx.changed() => {
                        if changed.is_ok() && *pgid_esrch_rx.borrow() {
                            read_esrch_deadline = Some(Instant::now() + PIPE_EOF_AFTER_ESRCH_TIMEOUT);
                        }
                        continue;
                    }
                }
            };

            // SAFETY: `buf` is a valid writable buffer.
            let n = unsafe {
                libc::read(
                    afd.as_raw_fd(),
                    buf.as_mut_ptr().cast::<libc::c_void>(),
                    buf.len(),
                )
            };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::WouldBlock {
                    guard.clear_ready();
                    continue;
                }
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Ok(());
            }
            break n as usize;
        };

        if n == 0 {
            return Ok(());
        }
        let text = String::from_utf8_lossy(&buf[..n]).into_owned();
        let ev = if is_stdout {
            AgentExecEvent::Stdout { data: text }
        } else {
            AgentExecEvent::Stderr { data: text }
        };
        if tx.send(ev).await.is_err() {
            // Receiver dropped; keep draining pipe until EOF so child doesn't hang on SIGPIPE/buffer.
            continue;
        }
    }
}

async fn wait_for_leader_then_pgid_esrch(
    leader_pid: i32,
    pgid: i32,
    post_exit_timeout: Duration,
) -> Result<Option<i32>, String> {
    let mut leader_exit_code: Option<i32> = None;
    let mut post_exit_deadline: Option<Instant> = None;

    loop {
        // Reap any exited process in `-pgid` (remember PR_SET_CHILD_SUBREAPER reparents all
        // descendants to us).
        loop {
            let mut status = 0 as libc::c_int;
            // SAFETY: valid waitpid(-pgid, ..., WNOHANG) call.
            let waited = unsafe { libc::waitpid(-pgid, &mut status, libc::WNOHANG) };
            if waited > 0 {
                if waited == leader_pid {
                    leader_exit_code = decode_wait_status(status);
                    if post_exit_deadline.is_none() {
                        post_exit_deadline = Some(Instant::now() + post_exit_timeout);
                    }
                }
                continue;
            }
            if waited == 0 {
                break;
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if err.raw_os_error() == Some(libc::ECHILD) {
                // No remaining unreaped children in `-pgid`. Now verify `kill(-pgid, 0) == ESRCH`.
                // SAFETY: signal 0 probes existence of process group `-pgid`.
                let kill_rc = unsafe { libc::kill(-pgid, 0) };
                if kill_rc != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                    return Ok(leader_exit_code);
                }
                if post_exit_deadline.is_none() {
                    post_exit_deadline = Some(Instant::now() + post_exit_timeout);
                }
                break;
            }
            return Err(format!("waitpid(-{pgid}) failed: {err}"));
        }

        if let Some(deadline) = post_exit_deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                // SAFETY: signal 0 check for diagnostics.
                let kill_rc = unsafe { libc::kill(-pgid, 0) };
                let kill_err = if kill_rc == 0 {
                    "still alive (kill(-pgid, 0) == 0)".to_owned()
                } else {
                    format!("kill(-pgid, 0) errno={}", io::Error::last_os_error())
                };
                return Err(format!(
                    "timed out waiting for waitpid(-{pgid})==ECHILD and kill(-{pgid}, 0)==ESRCH ({kill_err})"
                ));
            }
            sleep(remaining.min(Duration::from_millis(10))).await;
        } else {
            sleep(Duration::from_millis(10)).await;
        }
    }
}

fn decode_wait_status(status: libc::c_int) -> Option<i32> {
    if libc::WIFEXITED(status) {
        Some(libc::WEXITSTATUS(status))
    } else if libc::WIFSIGNALED(status) {
        Some(128 + libc::WTERMSIG(status))
    } else {
        None
    }
}

fn reap_spawner_pid(pid: i32) {
    let deadline = Instant::now() + Duration::from_millis(200);
    loop {
        let mut status = 0 as libc::c_int;
        // SAFETY: valid waitpid on our direct spawner child.
        let rc = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if rc == pid {
            return;
        }
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        if Instant::now() >= deadline {
            // SAFETY: force-terminate hung spawner child on Drop so tests never hang.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
                let _ = libc::waitpid(pid, &mut status, 0);
            }
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

// ---------------------------------------------------------------------------
// Wire encoding & SCM_RIGHTS FD passing (agent -> spawner)
// ---------------------------------------------------------------------------

fn encode_spawn_message(
    req_seq: u64,
    flags: u32,
    cwd: &Path,
    exec_path: &Path,
    argv: &[CString],
    envp: &[CString],
) -> Result<Vec<u8>, Buck2AgentError> {
    if argv.is_empty() || argv.len() > SPAWN_MAX_ARGS {
        return Err(Buck2AgentError::InvalidRequest {
            reason: format!("argv length {} out of bounds", argv.len()),
        });
    }
    if envp.len() > SPAWN_MAX_ENVS {
        return Err(Buck2AgentError::InvalidRequest {
            reason: format!("envp length {} out of bounds", envp.len()),
        });
    }
    let cwd_c = path_to_cstring(cwd, "cwd")?;
    let exec_c = path_to_cstring(exec_path, "exec_path")?;

    let mut body = Vec::new();
    body.extend_from_slice(cwd_c.as_bytes_with_nul());
    body.extend_from_slice(exec_c.as_bytes_with_nul());
    for a in argv {
        body.extend_from_slice(a.as_bytes_with_nul());
    }
    for e in envp {
        body.extend_from_slice(e.as_bytes_with_nul());
    }

    let total_len = 36 + body.len();
    if total_len > SPAWN_MAX_MSG_BYTES {
        return Err(Buck2AgentError::InvalidRequest {
            reason: format!(
                "spawn request payload ({total_len} bytes) exceeds {SPAWN_MAX_MSG_BYTES} bytes"
            ),
        });
    }

    let mut msg = Vec::with_capacity(total_len);
    msg.extend_from_slice(&SPAWN_MSG_MAGIC.to_le_bytes());
    msg.extend_from_slice(&flags.to_le_bytes());
    msg.extend_from_slice(&(cwd_c.as_bytes_with_nul().len() as u32).to_le_bytes());
    msg.extend_from_slice(&(exec_c.as_bytes_with_nul().len() as u32).to_le_bytes());
    msg.extend_from_slice(&(argv.len() as u32).to_le_bytes());
    msg.extend_from_slice(&(envp.len() as u32).to_le_bytes());
    msg.extend_from_slice(&(body.len() as u32).to_le_bytes());
    msg.extend_from_slice(&req_seq.to_le_bytes());
    msg.extend_from_slice(&body);
    Ok(msg)
}

#[repr(C)]
struct AlignedCmsgBuf {
    _align: [libc::cmsghdr; 0],
    buf: [u8; 256],
}

fn send_seqpacket_with_fds(sock: RawFd, payload: &[u8], fds: &[RawFd]) -> io::Result<()> {
    if fds.len() > SPAWN_MAX_FDS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "too many FDs for SCM_RIGHTS",
        ));
    }
    let mut iov = libc::iovec {
        iov_base: payload.as_ptr() as *mut libc::c_void,
        iov_len: payload.len(),
    };
    let mut cmsg_storage = AlignedCmsgBuf {
        _align: [],
        buf: [0u8; 256],
    };
    let fd_bytes_len = std::mem::size_of_val(fds);
    // SAFETY: `CMSG_SPACE` and `CMSG_LEN` compute standard ancillary buffer sizes.
    let cmsg_space = unsafe { libc::CMSG_SPACE(fd_bytes_len as u32) } as usize;
    if cmsg_space > cmsg_storage.buf.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "SCM_RIGHTS buffer overflow",
        ));
    }

    // SAFETY: zero-initializing msghdr is standard and valid on Linux.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg_storage.buf.as_mut_ptr().cast::<libc::c_void>();
    msg.msg_controllen = cmsg_space;

    // SAFETY: `msg_control` is properly aligned and sized via `CMSG_SPACE`.
    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        if cmsg.is_null() {
            return Err(io::Error::other("CMSG_FIRSTHDR returned null"));
        }
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(fd_bytes_len as u32) as usize;
        std::ptr::copy_nonoverlapping(
            fds.as_ptr().cast::<u8>(),
            libc::CMSG_DATA(cmsg),
            fd_bytes_len,
        );
    }

    loop {
        // SAFETY: `msg` and its referenced buffers remain valid for the duration of `sendmsg`.
        let rc = unsafe { libc::sendmsg(sock, &msg, libc::MSG_NOSIGNAL) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        return Ok(());
    }
}

// ---------------------------------------------------------------------------
// Async-signal-safe PreLockSpawner, Intermediate M, and Child implementation
// (ZERO heap allocations, ZERO Rust std locks, direct libc syscalls ONLY)
// ---------------------------------------------------------------------------

fn spawner_child_main(mut sock_c: RawFd) -> ! {
    // Move `sock_c` to fd 3 (if not already 3) and ensure FDs 0, 1, 2 are occupied (with
    // `/dev/null` if closed in a daemonized container) so all future `SCM_RIGHTS` FDs receive
    // descriptor numbers >= 4.
    if sock_c != 3 {
        // SAFETY: dup2 onto fd 3 and close original sock_c.
        unsafe {
            if libc::dup2(sock_c, 3) < 0 {
                libc::_exit(90);
            }
            libc::close(sock_c);
        }
        sock_c = 3;
    }
    let devnull_path = b"/dev/null\0";
    let mut std_fd = 0 as RawFd;
    while std_fd <= 2 {
        // SAFETY: check whether std_fd is open; if EBADF, bind `/dev/null` to it.
        unsafe {
            if libc::fcntl(std_fd, libc::F_GETFD) < 0 {
                let dn = libc::open(devnull_path.as_ptr().cast::<libc::c_char>(), libc::O_RDWR);
                if dn >= 0 && dn != std_fd {
                    let _ = libc::dup2(dn, std_fd);
                    libc::close(dn);
                }
            }
        }
        std_fd += 1;
    }
    // SAFETY: ensure FD_CLOEXEC on sock_c (dup2 clears CLOEXEC).
    unsafe {
        if libc::fcntl(sock_c, libc::F_SETFD, libc::FD_CLOEXEC) != 0 {
            libc::_exit(91);
        }
    }
    close_all_fds_from(4);

    // Signal ready `'R'` to parent agent BEFORE agent opens `.agent_instance.lock`.
    let ready = *b"R";
    // SAFETY: sending 1-byte ready signal on valid sock_c.
    let rc = unsafe {
        libc::send(
            sock_c,
            ready.as_ptr().cast::<libc::c_void>(),
            1,
            libc::MSG_NOSIGNAL,
        )
    };
    if rc != 1 {
        // SAFETY: immediate exit on ready-send failure.
        unsafe { libc::_exit(92) };
    }

    spawner_loop(sock_c);
}

fn close_all_fds_from(first_fd: u32) {
    // Try Linux `close_range(first_fd, u32::MAX, 0)` first (O(1), async-signal-safe).
    // SAFETY: Linux close_range syscall.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_close_range,
            first_fd as libc::c_uint,
            libc::c_uint::MAX,
            0 as libc::c_uint,
        )
    };
    if rc == 0 {
        return;
    }
    // Fallback for older kernels without close_range.
    let mut rlim = libc::rlimit {
        rlim_cur: 4096,
        rlim_max: 4096,
    };
    // SAFETY: standard getrlimit call.
    let max_fd = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut rlim) } == 0 {
        let cap = if rlim.rlim_cur > 65536 {
            65536
        } else {
            rlim.rlim_cur
        };
        cap as i32
    } else {
        4096
    };
    let mut fd = first_fd as i32;
    while fd < max_fd {
        // SAFETY: closing unused FDs is safe even if already closed (EBADF ignored).
        unsafe {
            libc::close(fd);
        }
        fd += 1;
    }
}

fn spawner_loop(sock_c: RawFd) -> ! {
    let mut msg_buf = [0u8; SPAWN_MAX_MSG_BYTES];
    let mut cmsg_storage = AlignedCmsgBuf {
        _align: [],
        buf: [0u8; 256],
    };

    loop {
        let mut iov = libc::iovec {
            iov_base: msg_buf.as_mut_ptr().cast::<libc::c_void>(),
            iov_len: msg_buf.len(),
        };
        // SAFETY: zero-initializing msghdr is valid.
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cmsg_storage.buf.as_mut_ptr().cast::<libc::c_void>();
        msg.msg_controllen = cmsg_storage.buf.len();

        // Role 2: MUST receive with `MSG_CMSG_CLOEXEC` AND defensively set/verify `FD_CLOEXEC`.
        // SAFETY: buffers are valid stack arrays.
        let n = unsafe { libc::recvmsg(sock_c, &mut msg, libc::MSG_CMSG_CLOEXEC) };
        if n < 0 {
            let err = last_errno_raw();
            if err == libc::EINTR {
                continue;
            }
            // SAFETY: exit spawner on fatal socket error.
            unsafe { libc::_exit(0) };
        }
        if n == 0 {
            // Agent closed socket or died (EOF) -> exit cleanly.
            // SAFETY: immediate exit on EOF.
            unsafe { libc::_exit(0) };
        }

        // Extract ALL received FDs from SCM_RIGHTS so we can ALWAYS close every single one on any
        // error or after fork(M).
        let mut recv_fds = [-1 as RawFd; SPAWN_MAX_FDS];
        let mut recv_fd_count = 0usize;
        let mut extra_fd_overflow = false;
        // SAFETY: walking cmsg chain returned by kernel recvmsg.
        unsafe {
            let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
            while !cmsg.is_null() {
                if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                    let hdr_len = libc::CMSG_LEN(0) as usize;
                    if (*cmsg).cmsg_len >= hdr_len {
                        let data_len = (*cmsg).cmsg_len - hdr_len;
                        let count = data_len / std::mem::size_of::<RawFd>();
                        let data_ptr = libc::CMSG_DATA(cmsg);
                        let mut i = 0usize;
                        while i < count {
                            let mut fd: RawFd = -1;
                            std::ptr::copy_nonoverlapping(
                                data_ptr.add(i * std::mem::size_of::<RawFd>()),
                                (&mut fd as *mut RawFd).cast::<u8>(),
                                std::mem::size_of::<RawFd>(),
                            );
                            if recv_fd_count < SPAWN_MAX_FDS {
                                recv_fds[recv_fd_count] = fd;
                                recv_fd_count += 1;
                            } else {
                                // Overflow FD: close immediately to avoid leak.
                                libc::close(fd);
                                extra_fd_overflow = true;
                            }
                            i += 1;
                        }
                    }
                }
                cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
            }
        }

        // Defensively enforce and verify FD_CLOEXEC on every received FD.
        let mut cloexec_ok = true;
        let mut idx = 0usize;
        while idx < recv_fd_count {
            let fd = recv_fds[idx];
            // SAFETY: setting and verifying FD_CLOEXEC on valid received fd.
            unsafe {
                if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) != 0 {
                    cloexec_ok = false;
                } else {
                    let get_flags = libc::fcntl(fd, libc::F_GETFD);
                    if get_flags < 0 || (get_flags & libc::FD_CLOEXEC) == 0 {
                        cloexec_ok = false;
                    }
                }
            }
            idx += 1;
        }

        if extra_fd_overflow || !cloexec_ok || (n as usize) < 36 {
            close_fd_slice(&recv_fds[..recv_fd_count]);
            send_spawner_reply(sock_c, -1, 0, libc::EINVAL, 0);
            continue;
        }

        let magic = u32::from_le_bytes([msg_buf[0], msg_buf[1], msg_buf[2], msg_buf[3]]);
        let flags = u32::from_le_bytes([msg_buf[4], msg_buf[5], msg_buf[6], msg_buf[7]]);
        let cwd_len =
            u32::from_le_bytes([msg_buf[8], msg_buf[9], msg_buf[10], msg_buf[11]]) as usize;
        let exec_len =
            u32::from_le_bytes([msg_buf[12], msg_buf[13], msg_buf[14], msg_buf[15]]) as usize;
        let argc =
            u32::from_le_bytes([msg_buf[16], msg_buf[17], msg_buf[18], msg_buf[19]]) as usize;
        let envc =
            u32::from_le_bytes([msg_buf[20], msg_buf[21], msg_buf[22], msg_buf[23]]) as usize;
        let body_len =
            u32::from_le_bytes([msg_buf[24], msg_buf[25], msg_buf[26], msg_buf[27]]) as usize;
        let req_seq = u64::from_le_bytes([
            msg_buf[28],
            msg_buf[29],
            msg_buf[30],
            msg_buf[31],
            msg_buf[32],
            msg_buf[33],
            msg_buf[34],
            msg_buf[35],
        ]);

        #[cfg(test)]
        let (has_m_gate, has_pgid_gate, expected_fds, flags_ok) = {
            let hm = (flags & SPAWN_FLAG_TEST_M_GATE) != 0;
            let hp = (flags & SPAWN_FLAG_TEST_PRE_SETPGID_GATE) != 0;
            let unknown =
                (flags & !(SPAWN_FLAG_TEST_M_GATE | SPAWN_FLAG_TEST_PRE_SETPGID_GATE)) != 0;
            (
                hm,
                hp,
                5 + usize::from(hm) * 2 + usize::from(hp) * 2,
                !unknown,
            )
        };
        #[cfg(not(test))]
        let (expected_fds, flags_ok) = (5usize, flags == 0);

        if magic != SPAWN_MSG_MAGIC
            || !flags_ok
            || recv_fd_count != expected_fds
            || 36 + body_len != n as usize
            || argc == 0
            || argc > SPAWN_MAX_ARGS
            || envc > SPAWN_MAX_ENVS
        {
            close_fd_slice(&recv_fds[..recv_fd_count]);
            send_spawner_reply(sock_c, -2, 0, libc::EINVAL, req_seq);
            continue;
        }

        // Parse C-string pointers in-place inside `msg_buf` (zero heap allocation).
        let body = &msg_buf[36..36 + body_len];
        let mut cursor = 0usize;
        if cwd_len == 0 || cursor + cwd_len > body.len() || body[cursor + cwd_len - 1] != 0 {
            close_fd_slice(&recv_fds[..recv_fd_count]);
            send_spawner_reply(sock_c, -3, 0, libc::EINVAL, req_seq);
            continue;
        }
        let cwd_ptr = body[cursor..].as_ptr().cast::<libc::c_char>();
        cursor += cwd_len;

        if exec_len == 0 || cursor + exec_len > body.len() || body[cursor + exec_len - 1] != 0 {
            close_fd_slice(&recv_fds[..recv_fd_count]);
            send_spawner_reply(sock_c, -4, 0, libc::EINVAL, req_seq);
            continue;
        }
        let exec_ptr = body[cursor..].as_ptr().cast::<libc::c_char>();
        cursor += exec_len;

        let mut argv_ptrs: [*const libc::c_char; SPAWN_MAX_ARGS + 1] =
            [std::ptr::null(); SPAWN_MAX_ARGS + 1];
        let mut envp_ptrs: [*const libc::c_char; SPAWN_MAX_ENVS + 1] =
            [std::ptr::null(); SPAWN_MAX_ENVS + 1];

        let mut parse_ok = true;
        let mut ai = 0usize;
        while ai < argc {
            if let Some(nul_rel) = find_nul(&body[cursor..]) {
                argv_ptrs[ai] = body[cursor..].as_ptr().cast::<libc::c_char>();
                cursor += nul_rel + 1;
            } else {
                parse_ok = false;
                break;
            }
            ai += 1;
        }
        argv_ptrs[argc] = std::ptr::null();

        let mut ei = 0usize;
        while parse_ok && ei < envc {
            if let Some(nul_rel) = find_nul(&body[cursor..]) {
                envp_ptrs[ei] = body[cursor..].as_ptr().cast::<libc::c_char>();
                cursor += nul_rel + 1;
            } else {
                parse_ok = false;
                break;
            }
            ei += 1;
        }
        envp_ptrs[envc] = std::ptr::null();

        if !parse_ok || cursor != body.len() {
            close_fd_slice(&recv_fds[..recv_fd_count]);
            send_spawner_reply(sock_c, -5, 0, libc::EINVAL, req_seq);
            continue;
        }

        // Unpack the received FDs.
        let go_r = recv_fds[0];
        let err_w = recv_fds[1];
        let rdy_w = recv_fds[2];
        let out_w = recv_fds[3];
        let eo_w = recv_fds[4];
        #[cfg(test)]
        let (m_gate, pgid_gate) = {
            let mut next_fd = 5usize;
            let mg = if has_m_gate {
                let pair = (recv_fds[next_fd], recv_fds[next_fd + 1]);
                next_fd += 2;
                Some(pair)
            } else {
                None
            };
            let pg = if has_pgid_gate {
                Some((recv_fds[next_fd], recv_fds[next_fd + 1]))
            } else {
                None
            };
            (mg, pg)
        };

        // Create internal O_CLOEXEC `pid_pipe`.
        let mut pid_pipe = [-1 as RawFd; 2];
        // SAFETY: valid 2-element array.
        if unsafe { libc::pipe2(pid_pipe.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            let e = last_errno_raw();
            close_fd_slice(&recv_fds[..recv_fd_count]);
            send_spawner_reply(sock_c, -6, 0, e, req_seq);
            continue;
        }
        let pid_r = pid_pipe[0];
        let pid_w = pid_pipe[1];

        // Fork intermediate process `M`.
        // SAFETY: `M` uses zero heap allocations and exits via `_exit(0)`.
        let m_pid = unsafe { libc::fork() };
        if m_pid < 0 {
            let e = last_errno_raw();
            close_fd_slice(&recv_fds[..recv_fd_count]);
            unsafe {
                libc::close(pid_r);
                libc::close(pid_w);
            }
            send_spawner_reply(sock_c, -7, 0, e, req_seq);
            continue;
        }

        if m_pid == 0 {
            // Role 3: Intermediate process `M`.
            intermediate_m_main(
                sock_c,
                pid_r,
                pid_w,
                go_r,
                err_w,
                rdy_w,
                out_w,
                eo_w,
                #[cfg(test)]
                m_gate,
                #[cfg(test)]
                pgid_gate,
                cwd_ptr,
                exec_ptr,
                &argv_ptrs,
                &envp_ptrs,
            );
        }

        // Role 2 (`spawner` parent of `M`):
        // IMMEDIATELY close ALL received request FDs and `pid_w` so spawner NEVER holds any build
        // pipe write end.
        close_fd_slice(&recv_fds[..recv_fd_count]);
        unsafe {
            libc::close(pid_w);
        }

        // Read `(child_pid, fork_errno)` from `pid_r`, then close `pid_r`.
        let mut pid_msg = [0u8; 8];
        let pid_read_ok = read_exact_raw(pid_r, &mut pid_msg);
        unsafe {
            libc::close(pid_r);
        }

        // MUST wait for `M` to completely exit before reporting `child_pid` to `agent`!
        let mut m_status = 0 as libc::c_int;
        loop {
            // SAFETY: waiting on direct child `m_pid`.
            let w = unsafe { libc::waitpid(m_pid, &mut m_status, 0) };
            if w < 0 && last_errno_raw() == libc::EINTR {
                continue;
            }
            break;
        }

        if !pid_read_ok {
            send_spawner_reply(sock_c, -8, 0, libc::EPIPE, req_seq);
            continue;
        }

        let child_pid = i32::from_le_bytes([pid_msg[0], pid_msg[1], pid_msg[2], pid_msg[3]]);
        let fork_errno = i32::from_le_bytes([pid_msg[4], pid_msg[5], pid_msg[6], pid_msg[7]]);
        if child_pid <= 0 {
            send_spawner_reply(sock_c, -9, 0, fork_errno, req_seq);
        } else {
            send_spawner_reply(sock_c, 0, child_pid, 0, req_seq);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn intermediate_m_main(
    sock_c: RawFd,
    pid_r: RawFd,
    pid_w: RawFd,
    go_r: RawFd,
    err_w: RawFd,
    rdy_w: RawFd,
    out_w: RawFd,
    eo_w: RawFd,
    #[cfg(test)] m_gate: Option<(RawFd, RawFd)>,
    #[cfg(test)] pgid_gate: Option<(RawFd, RawFd)>,
    cwd_ptr: *const libc::c_char,
    exec_ptr: *const libc::c_char,
    argv_ptrs: &[*const libc::c_char; SPAWN_MAX_ARGS + 1],
    envp_ptrs: &[*const libc::c_char; SPAWN_MAX_ENVS + 1],
) -> ! {
    // Role 3 (`M`): close `sock_c` and `pid_r` immediately.
    unsafe {
        libc::close(sock_c);
        libc::close(pid_r);
    }

    // Fork `child`.
    // SAFETY: `child` uses zero heap allocations and runs `execve` or `_exit`.
    let child_pid = unsafe { libc::fork() };
    let fork_errno = if child_pid < 0 { last_errno_raw() } else { 0 };

    if child_pid == 0 {
        // Role 4 (`child`): immediately close `pid_w` and `m_gate` (if any).
        unsafe {
            libc::close(pid_w);
            #[cfg(test)]
            if let Some((mn_w, mr_r)) = m_gate {
                libc::close(mn_w);
                libc::close(mr_r);
            }
        }
        exec_child_main(
            go_r,
            err_w,
            rdy_w,
            out_w,
            eo_w,
            #[cfg(test)]
            pgid_gate,
            cwd_ptr,
            exec_ptr,
            argv_ptrs,
            envp_ptrs,
        );
    }

    // Role 3 (`M` parent of `child`): IMMEDIATELY close all 5 core FDs and child-only `pgid_gate`
    // regardless of whether `fork(child)` succeeded or failed.
    unsafe {
        libc::close(go_r);
        libc::close(err_w);
        libc::close(rdy_w);
        libc::close(out_w);
        libc::close(eo_w);
        #[cfg(test)]
        if let Some((notify_w, release_r)) = pgid_gate {
            libc::close(notify_w);
            libc::close(release_r);
        }
    }

    // Write `(child_pid, fork_errno)` to `pid_w`, then close `pid_w`.
    let mut out_msg = [0u8; 8];
    out_msg[0..4].copy_from_slice(&child_pid.to_le_bytes());
    out_msg[4..8].copy_from_slice(&fork_errno.to_le_bytes());
    let _ = write_all_exact_raw(pid_w, &out_msg);
    unsafe {
        libc::close(pid_w);
    }

    // Optional test-only `test_m_pre_exit_gate = (mn_w, mr_r)`: notify `(m_pid, child_pid)` and
    // block until `'R'` or EOF, then close and `_exit(0)`.
    #[cfg(test)]
    if let Some((mn_w, mr_r)) = m_gate {
        if child_pid > 0 {
            let m_pid = unsafe { libc::getpid() };
            let mut gate_msg = [0u8; 8];
            gate_msg[0..4].copy_from_slice(&m_pid.to_le_bytes());
            gate_msg[4..8].copy_from_slice(&child_pid.to_le_bytes());
            let _ = write_all_exact_raw(mn_w, &gate_msg);
            unsafe {
                libc::close(mn_w);
            }
            let mut release_byte = [0u8; 1];
            let _ = read_exact_raw(mr_r, &mut release_byte);
            unsafe {
                libc::close(mr_r);
            }
        } else {
            unsafe {
                libc::close(mn_w);
                libc::close(mr_r);
            }
        }
    }

    // Immediately `_exit(0)` so `spawner`'s `waitpid(M, 0)` completes and Linux reparents `child`
    // directly to `agent` (via `PR_SET_CHILD_SUBREAPER`).
    unsafe { libc::_exit(0) };
}

#[allow(clippy::too_many_arguments)]
fn exec_child_main(
    go_r: RawFd,
    err_w: RawFd,
    rdy_w: RawFd,
    out_w: RawFd,
    eo_w: RawFd,
    #[cfg(test)] pgid_gate: Option<(RawFd, RawFd)>,
    cwd_ptr: *const libc::c_char,
    exec_ptr: *const libc::c_char,
    argv_ptrs: &[*const libc::c_char; SPAWN_MAX_ARGS + 1],
    envp_ptrs: &[*const libc::c_char; SPAWN_MAX_ENVS + 1],
) -> ! {
    // Role 4 (`child`): bind `/dev/null` -> 0, `out_w` -> 1, `eo_w` -> 2 and close original FDs.
    let devnull_path = b"/dev/null\0";
    // SAFETY: NUL-terminated static literal path.
    let devnull = unsafe {
        libc::open(
            devnull_path.as_ptr().cast::<libc::c_char>(),
            libc::O_RDONLY | libc::O_CLOEXEC,
        )
    };
    if devnull < 0 {
        child_report_errno_and_exit(err_w, last_errno_raw(), 126);
    }
    // SAFETY: dup2 onto stdin/stdout/stderr and close original descriptors > 2.
    unsafe {
        if devnull != 0 {
            if libc::dup2(devnull, 0) < 0 {
                child_report_errno_and_exit(err_w, last_errno_raw(), 126);
            }
            libc::close(devnull);
        }
        if out_w != 1 {
            if libc::dup2(out_w, 1) < 0 {
                child_report_errno_and_exit(err_w, last_errno_raw(), 126);
            }
            libc::close(out_w);
        }
        if eo_w != 2 {
            if libc::dup2(eo_w, 2) < 0 {
                child_report_errno_and_exit(err_w, last_errno_raw(), 126);
            }
            libc::close(eo_w);
        }
    }

    // Explicitly set and verify `FD_CLOEXEC` on `{go_r, err_w, rdy_w}` (and optional `pgid_gate`
    // in test builds) without relying on SCM_RIGHTS sender inheritance.
    if !ensure_and_verify_cloexec(go_r)
        || !ensure_and_verify_cloexec(err_w)
        || !ensure_and_verify_cloexec(rdy_w)
    {
        child_report_errno_and_exit(err_w, libc::EBADF, 126);
    }
    #[cfg(test)]
    if let Some((notify_w, release_r)) = pgid_gate
        && (!ensure_and_verify_cloexec(notify_w) || !ensure_and_verify_cloexec(release_r))
    {
        child_report_errno_and_exit(err_w, libc::EBADF, 126);
    }

    // Optional test-only `test_pre_setpgid_gate`: write `'B'` BEFORE `setpgid(0, 0)` and `'P'`,
    // then block waiting for release byte (exit immediately on EOF).
    #[cfg(test)]
    if let Some((notify_w, release_r)) = pgid_gate {
        let _ = write_all_exact_raw(notify_w, b"B");
        unsafe {
            libc::close(notify_w);
        }
        let mut gate_byte = [0u8; 1];
        let got_byte = read_exact_raw(release_r, &mut gate_byte);
        unsafe {
            libc::close(release_r);
        }
        if !got_byte {
            unsafe {
                libc::close(rdy_w);
                libc::close(go_r);
                libc::close(err_w);
                libc::_exit(125);
            }
        }
    }

    // Create dedicated process group (`pgid == child_pid`) BEFORE signaling `'P'`.
    // SAFETY: `setpgid(0, 0)` puts this child in its own process group.
    if unsafe { libc::setpgid(0, 0) } != 0 {
        child_report_errno_and_exit(err_w, last_errno_raw(), 126);
    }

    // Signal `'P'` on `rdy_w` and IMMEDIATELY close `rdy_w`.
    if !write_all_exact_raw(rdy_w, b"P") {
        unsafe {
            libc::close(rdy_w);
            libc::_exit(126);
        }
    }
    unsafe {
        libc::close(rdy_w);
    }

    // Block on `go_r` until agent writes `'G'` (EOF or any other byte -> immediate `_exit(125)`).
    let mut go_byte = [0u8; 1];
    let got_go = read_exact_raw(go_r, &mut go_byte);
    if !got_go || go_byte[0] != b'G' {
        unsafe {
            libc::close(go_r);
            libc::close(err_w);
            libc::_exit(125);
        }
    }

    // Change directory to `cwd` and execute `buck2` via `execve` (zero shell).
    // SAFETY: `cwd_ptr`, `exec_ptr`, `argv_ptrs`, and `envp_ptrs` point to valid NUL-terminated
    // strings inside the inherited stack buffer.
    unsafe {
        if libc::chdir(cwd_ptr) != 0 {
            child_report_errno_and_exit(err_w, last_errno_raw(), 127);
        }
        libc::execve(exec_ptr, argv_ptrs.as_ptr(), envp_ptrs.as_ptr());
        child_report_errno_and_exit(err_w, last_errno_raw(), 127);
    }
}

fn ensure_and_verify_cloexec(fd: RawFd) -> bool {
    // SAFETY: standard fcntl set/get FD_CLOEXEC on valid fd.
    unsafe {
        if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) != 0 {
            return false;
        }
        let flags = libc::fcntl(fd, libc::F_GETFD);
        flags >= 0 && (flags & libc::FD_CLOEXEC) != 0
    }
}

fn child_report_errno_and_exit(err_w: RawFd, errno_val: i32, exit_code: i32) -> ! {
    let bytes = errno_val.to_le_bytes();
    let _ = write_all_exact_raw(err_w, &bytes);
    unsafe {
        libc::close(err_w);
        libc::_exit(exit_code);
    }
}

fn send_spawner_reply(sock_c: RawFd, status: i32, child_pid: i32, errno_val: i32, req_seq: u64) {
    let mut reply = [0u8; 24];
    reply[0..4].copy_from_slice(&SPAWN_REPLY_MAGIC.to_le_bytes());
    reply[4..8].copy_from_slice(&status.to_le_bytes());
    reply[8..12].copy_from_slice(&child_pid.to_le_bytes());
    reply[12..16].copy_from_slice(&errno_val.to_le_bytes());
    reply[16..24].copy_from_slice(&req_seq.to_le_bytes());
    loop {
        // SAFETY: sending 24-byte reply on valid sock_c.
        let rc = unsafe {
            libc::send(
                sock_c,
                reply.as_ptr().cast::<libc::c_void>(),
                reply.len(),
                libc::MSG_NOSIGNAL,
            )
        };
        if rc < 0 && last_errno_raw() == libc::EINTR {
            continue;
        }
        break;
    }
}

fn close_fd_slice(fds: &[RawFd]) {
    let mut i = 0usize;
    while i < fds.len() {
        if fds[i] >= 0 {
            // SAFETY: closing owned raw fd.
            unsafe {
                libc::close(fds[i]);
            }
        }
        i += 1;
    }
}

fn find_nul(slice: &[u8]) -> Option<usize> {
    let mut i = 0usize;
    while i < slice.len() {
        if slice[i] == 0 {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn read_exact_raw(fd: RawFd, buf: &mut [u8]) -> bool {
    let mut off = 0usize;
    while off < buf.len() {
        // SAFETY: `buf[off..]` is valid writable memory.
        let n = unsafe {
            libc::read(
                fd,
                buf[off..].as_mut_ptr().cast::<libc::c_void>(),
                buf.len() - off,
            )
        };
        if n < 0 {
            if last_errno_raw() == libc::EINTR {
                continue;
            }
            return false;
        }
        if n == 0 {
            return false;
        }
        off += n as usize;
    }
    true
}

fn write_all_exact_raw(fd: RawFd, buf: &[u8]) -> bool {
    let mut off = 0usize;
    while off < buf.len() {
        // SAFETY: `buf[off..]` is valid readable memory.
        let n = unsafe {
            libc::write(
                fd,
                buf[off..].as_ptr().cast::<libc::c_void>(),
                buf.len() - off,
            )
        };
        if n < 0 {
            if last_errno_raw() == libc::EINTR {
                continue;
            }
            return false;
        }
        if n == 0 {
            return false;
        }
        off += n as usize;
    }
    true
}

fn last_errno_raw() -> i32 {
    // SAFETY: `__errno_location` returns thread-local errno pointer on Linux.
    unsafe { *libc::__errno_location() }
}

// ---------------------------------------------------------------------------
// Unit tests (WK-09)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn write_executable_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, body).expect("write script");
        let mut perms = fs::metadata(&path).expect("meta").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).expect("chmod +x");
        path
    }

    async fn collect_events(mut rx: mpsc::Receiver<AgentExecEvent>) -> Vec<AgentExecEvent> {
        let mut events = Vec::new();
        while let Some(ev) = rx.recv().await {
            events.push(ev);
        }
        events
    }

    async fn wait_for_proc_state(pid: i32, expected: char, timeout: Duration) -> ProcStatInfo {
        let deadline = Instant::now() + timeout;
        loop {
            if let Ok(info) = read_proc_stat(pid)
                && info.state == expected
            {
                return info;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for pid {pid} state '{expected}'"
            );
            sleep(Duration::from_millis(10)).await;
        }
    }

    struct TestServer {
        base_url: String,
        handle: tokio::task::JoinHandle<()>,
    }

    impl TestServer {
        async fn start(router: Router) -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind ephemeral listener");
            let addr = listener.local_addr().expect("local addr");
            let handle = tokio::spawn(async move {
                let _ = axum::serve(listener, router).await;
            });
            Self {
                base_url: format!("http://{addr}"),
                handle,
            }
        }

        async fn shutdown(self) {
            self.handle.abort();
            let _ = self.handle.await;
        }
    }

    async fn drop_agent_cleanly(agent: Arc<Buck2Agent>) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Arc::strong_count(&agent) > 1 {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for background tasks to drop Arc<Buck2Agent>"
            );
            sleep(Duration::from_millis(5)).await;
        }
        drop(agent);
    }

    async fn http_health(router: &Router) -> (StatusCode, AgentHealthResponse) {
        let srv = TestServer::start(router.clone()).await;
        let client = reqwest::Client::new();
        let resp = client
            .get(format!("{}/health", srv.base_url))
            .send()
            .await
            .expect("health response");
        let status = StatusCode::from_u16(resp.status().as_u16()).expect("status");
        let body = resp.bytes().await.expect("health body");
        srv.shutdown().await;
        let parsed: AgentHealthResponse = serde_json::from_slice(&body).expect("parse health json");
        (status, parsed)
    }

    async fn http_exec_ndjson(
        router: &Router,
        req: &AgentExecRequest,
    ) -> (StatusCode, Vec<AgentExecEvent>, String) {
        let srv = TestServer::start(router.clone()).await;
        let client = reqwest::Client::new();
        let resp = client
            .post(format!("{}/v1/exec", srv.base_url))
            .json(req)
            .send()
            .await
            .expect("exec response");
        let status = StatusCode::from_u16(resp.status().as_u16()).expect("status");
        let raw = resp.text().await.expect("exec body");
        srv.shutdown().await;
        if status != StatusCode::OK {
            return (status, Vec::new(), raw);
        }
        let events = raw
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str::<AgentExecEvent>(l).expect("parse ndjson line"))
            .collect();
        (status, events, raw)
    }

    #[test]
    fn rejects_control_chars_flag_injection_and_path_iso() {
        // Valid targets
        assert!(validate_worker_target("//smoke:ok").is_ok());
        assert!(validate_worker_target("//apps/api:server").is_ok());
        assert!(validate_worker_target("//...").is_err()); // contains ".." rejected by contracts

        // Flag injection
        assert!(validate_worker_target("-v").is_err());
        assert!(validate_worker_target("--no-buckd").is_err());
        assert!(validate_worker_target("-//smoke:ok").is_err());

        // Leading / trailing whitespace
        assert!(validate_worker_target(" //smoke:ok").is_err());
        assert!(validate_worker_target("//smoke:ok ").is_err());
        assert!(validate_worker_target("\t//smoke:ok").is_err());
        assert!(validate_worker_target("//smoke:ok\n").is_err());

        // ASCII control chars 0x00..=0x1F and 0x7F
        for byte in (0x00u8..=0x1F).chain(std::iter::once(0x7F)) {
            let s = format!("//smoke:ok{}", byte as char);
            assert!(
                validate_worker_target(&s).is_err(),
                "must reject control byte 0x{byte:02x}"
            );
        }

        // Backslash / missing // / too long
        assert!(validate_worker_target("smoke:ok").is_err());
        assert!(validate_worker_target("//smoke\\bad").is_err());
        assert!(validate_worker_target(&format!("//{}", "a".repeat(255))).is_err());

        // Valid single-layer attempt_iso
        assert!(validate_attempt_iso("a").is_ok());
        assert!(validate_attempt_iso("att_01-foo.bar").is_ok());
        assert!(validate_attempt_iso(&"A".repeat(64)).is_ok());

        // Invalid attempt_iso: empty, >64, leading punctuation, '/', '\', '..', control chars
        assert!(validate_attempt_iso("").is_err());
        assert!(validate_attempt_iso(&"A".repeat(65)).is_err());
        assert!(validate_attempt_iso("-iso").is_err());
        assert!(validate_attempt_iso(".iso").is_err());
        assert!(validate_attempt_iso("_iso").is_err());
        assert!(validate_attempt_iso("a/b").is_err());
        assert!(validate_attempt_iso("/abs").is_err());
        assert!(validate_attempt_iso("a\\b").is_err());
        assert!(validate_attempt_iso("..").is_err());
        assert!(validate_attempt_iso("a..b").is_err());
        assert!(validate_attempt_iso("iso\nname").is_err());
        assert!(validate_attempt_iso("iso\0name").is_err());
        assert!(validate_attempt_iso("iso\x7fname").is_err());
        assert!(validate_attempt_iso("iso space").is_err());
    }

    #[tokio::test]
    async fn fork_go_pipe_exec_barriers_eof_and_startup_conversion() {
        let tmp = TempDir::new().expect("tmp");
        let state_root = tmp.path().join("state");
        let work_dir = tmp.path().join("work");
        fs::create_dir_all(&work_dir).expect("mkdir work");

        // Stub script prints open FDs in /proc/self/fd, then sleeps briefly so we prove `err_r`
        // reached bounded EOF BEFORE the child exited!
        let stub = write_executable_script(
            tmp.path(),
            "stub_buck2.sh",
            r#"#!/bin/sh
set -eu
FDS=$(ls -1 /proc/self/fd | sort -n | tr '\n' ',')
echo "OPEN_FDS=$FDS"
echo "HOME_VAL=$HOME"
echo "EXEC_ID=$ORION_EXEC_ID"
sleep 0.25
exit 0
"#,
        );

        let (mn_r, mn_w) = create_cloexec_pipe().expect("m notify pipe");
        let (mr_r, mr_w) = create_cloexec_pipe().expect("m release pipe");
        let (pgid_n_r, pgid_n_w) = create_cloexec_pipe().expect("pgid notify pipe");
        let (pgid_r_r, pgid_r_w) = create_cloexec_pipe().expect("pgid release pipe");

        let hooks = Arc::new(Buck2AgentTestHooks {
            m_pre_exit_gate: StdMutex::new(Some((mn_w, mr_r))),
            pre_setpgid_gate: StdMutex::new(Some((pgid_n_w, pgid_r_r))),
            ..Default::default()
        });

        let mut cfg = Buck2AgentConfig::new(state_root.clone());
        cfg.buck2_bin = stub;
        cfg.test_hooks = Some(Arc::clone(&hooks));
        let agent = Buck2Agent::start(cfg).expect("start agent");

        let req = AgentExecRequest {
            exec_id: "exec-barrier-01".to_owned(),
            attempt_iso: "iso-barrier-01".to_owned(),
            cwd: work_dir.clone(),
            targets: vec!["//smoke:ok".to_owned()],
        };
        let rx = agent.start_exec(req).await.expect("start_exec");

        // 1. M stops at `test_m_pre_exit_gate` and reports `(m_pid, child_pid)`.
        let mut m_buf = [0u8; 8];
        let mn_r_raw = mn_r.as_raw_fd();
        let read_m_ok = tokio::task::spawn_blocking(move || {
            read_exact_raw(mn_r_raw, &mut m_buf).then_some(m_buf)
        })
        .await
        .expect("join m read")
        .expect("read (m_pid, child_pid)");
        let m_pid = i32::from_le_bytes([read_m_ok[0], read_m_ok[1], read_m_ok[2], read_m_ok[3]]);
        let child_pid =
            i32::from_le_bytes([read_m_ok[4], read_m_ok[5], read_m_ok[6], read_m_ok[7]]);
        assert!(m_pid > 0 && child_pid > 0);
        // While M is paused before `_exit(0)`, agent MUST still be in `ReservedSpawning`.
        assert_eq!(
            agent.exec_lifecycle("exec-barrier-01").await,
            Some(ExecLifecycle::ReservedSpawning)
        );

        // 2. Child stops at `test_pre_setpgid_gate` and reports `'B'` BEFORE calling `setpgid(0, 0)`.
        let pgid_n_raw = pgid_n_r.as_raw_fd();
        let b_byte = tokio::task::spawn_blocking(move || {
            wait_read_one_byte_blocking(pgid_n_raw, Duration::from_secs(3))
        })
        .await
        .expect("join pgid notify")
        .expect("read 'B'");
        assert_eq!(b_byte, Some(b'B'));
        let child_stat_before = read_proc_stat(child_pid).expect("child stat before setpgid");
        assert_ne!(
            child_stat_before.pgrp, child_pid,
            "child must not have called setpgid(0, 0) while held at test_pre_setpgid_gate"
        );

        // 3. Release M via `'R'` -> spawner finishes `waitpid(M, 0)` -> agent enters `HandshakePending`.
        write_all_raw(mr_w.as_raw_fd(), b"R").expect("release M");
        drop(mr_w);
        drop(mn_r);

        let deadline = Instant::now() + Duration::from_secs(3);
        while agent.exec_lifecycle("exec-barrier-01").await
            != Some(ExecLifecycle::HandshakePending { child_pid })
        {
            assert!(
                Instant::now() < deadline,
                "agent did not enter HandshakePending"
            );
            sleep(Duration::from_millis(5)).await;
        }

        // 4. Release child pre-setpgid gate -> child runs setpgid, writes 'P', gets 'G', execve's.
        write_all_raw(pgid_r_w.as_raw_fd(), b"G").expect("release child gate");
        drop(pgid_r_w);
        drop(pgid_n_r);

        let events = collect_events(rx).await;
        let stdout: String = events
            .iter()
            .filter_map(|e| match e {
                AgentExecEvent::Stdout { data } => Some(data.as_str()),
                _ => None,
            })
            .collect();

        // Child `ls /proc/self/fd` sees only 0, 1, 2 (plus ls's own dir fd 3 when enumerating).
        assert!(
            stdout.contains("OPEN_FDS=0,1,2,3,") || stdout.contains("OPEN_FDS=0,1,2,"),
            "unexpected open FDs in exec'd child (FD_CLOEXEC leak?): {stdout}"
        );
        assert!(
            stdout.contains("EXEC_ID=exec-barrier-01"),
            "stdout={stdout}"
        );
        assert!(
            matches!(
                events.last(),
                Some(AgentExecEvent::Exit {
                    success: true,
                    exit_code: Some(0),
                    cleanup_ok: true,
                    cleanup_error: None
                })
            ),
            "expected clean exit, got {events:?}"
        );
        // Bounded EOF on `err_r` MUST occur immediately upon `execve`, well before child's 250ms sleep!
        let eof_ms = hooks
            .last_err_pipe_eof_ms
            .lock()
            .expect("lock")
            .expect("recorded err_r eof ms");
        assert!(
            eof_ms < 200,
            "err_r took {eof_ms}ms to reach EOF (expected < 200ms while child slept 250ms)"
        );

        // 5. Startup conversion test: drop agent, plant a leftover `.inflight_execs/leftover.json`,
        //    restart agent -> converts to `.agent_degraded.json` ONLY at startup -> `GET /health` 503.
        drop_agent_cleanly(agent).await;
        let leftover_path = inflight_exec_path(&state_root, "leftover-crash-01");
        persist_inflight_record(
            &leftover_path,
            &InflightExecRecord {
                schema_version: INFLIGHT_EXEC_SCHEMA_VERSION,
                exec_id: "leftover-crash-01".to_owned(),
                attempt_iso: "iso-leftover".to_owned(),
                cwd: work_dir.to_string_lossy().into_owned(),
                state: "running".to_owned(),
                pgid: Some(999_999),
                leader_start_ticks: Some(42),
                recorded_at_utc: now_rfc3339_utc(),
            },
        )
        .expect("plant leftover inflight");

        let restarted =
            Buck2Agent::start(Buck2AgentConfig::new(state_root.clone())).expect("restart agent");
        assert!(state_root.join(AGENT_DEGRADED_FILE).exists());
        assert!(
            leftover_path.exists(),
            "leftover inflight must be preserved"
        );
        let router = restarted.router();
        let (status, health) = http_health(&router).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(health.status, "degraded");
    }

    #[tokio::test]
    async fn cleanup_failure_emits_explicit_failure_and_degrades_for_each_dir() {
        let is_root = unsafe { libc::geteuid() } == 0;

        // Case A: `<cwd>/buck-out/<attempt_iso>` deletion failure (even when exit code == 0).
        // When non-root, triggers a REAL filesystem EACCES via `chmod 0500` on an inner directory;
        // falls back to fault injection only when running as uid 0.
        {
            let tmp = TempDir::new().expect("tmp A");
            let state_root = tmp.path().join("state");
            let work_dir = tmp.path().join("work");
            fs::create_dir_all(&work_dir).expect("mkdir work");

            let stub = write_executable_script(
                tmp.path(),
                "stub_ok_a.sh",
                r#"#!/bin/sh
set -eu
mkdir -p "buck-out/$ORION_ATTEMPT_ISO/locked"
echo "artifact" > "buck-out/$ORION_ATTEMPT_ISO/locked/out.txt"
chmod 0500 "buck-out/$ORION_ATTEMPT_ISO/locked"
echo "home" > "$HOME/home.txt"
exit 0
"#,
            );

            let mut cfg = Buck2AgentConfig::new(state_root.clone());
            cfg.buck2_bin = stub.clone();
            if is_root {
                cfg.test_hooks = Some(Arc::new(Buck2AgentTestHooks {
                    fail_buck_out_cleanup: true,
                    ..Default::default()
                }));
            }
            let agent = Buck2Agent::start(cfg).expect("start A");
            let router = agent.clone().router();

            let req = AgentExecRequest {
                exec_id: "exec-clean-a".to_owned(),
                attempt_iso: "iso-clean-a".to_owned(),
                cwd: work_dir.clone(),
                targets: vec!["//smoke:ok".to_owned()],
            };
            let (status, events, _) = http_exec_ndjson(&router, &req).await;
            assert_eq!(status, StatusCode::OK);
            match events.last() {
                Some(AgentExecEvent::Exit {
                    success,
                    exit_code,
                    cleanup_ok,
                    cleanup_error,
                }) => {
                    assert!(!success, "must fail when buck-out cleanup fails");
                    assert_eq!(*exit_code, Some(0));
                    assert!(!cleanup_ok);
                    assert!(
                        cleanup_error.as_deref().unwrap_or("").contains("buck-out"),
                        "cleanup_error={cleanup_error:?}"
                    );
                }
                other => panic!("expected Exit event, got {other:?}"),
            }
            assert!(state_root.join(AGENT_DEGRADED_FILE).exists());
            assert!(
                work_dir
                    .join("buck-out/iso-clean-a/locked/out.txt")
                    .exists()
            );
            assert!(inflight_exec_path(&state_root, "exec-clean-a").exists());

            let (h_status, _) = http_health(&router).await;
            assert_eq!(h_status, StatusCode::SERVICE_UNAVAILABLE);

            // Restart agent and verify persistent `503` across restart.
            drop(router);
            drop_agent_cleanly(agent).await;
            let mut restart_cfg = Buck2AgentConfig::new(state_root.clone());
            restart_cfg.buck2_bin = stub;
            let restarted = Buck2Agent::start(restart_cfg).expect("restart A");
            let r_router = restarted.router();
            let (rh_status, _) = http_health(&r_router).await;
            assert_eq!(rh_status, StatusCode::SERVICE_UNAVAILABLE);
            let (re_status, _, _) = http_exec_ndjson(
                &r_router,
                &AgentExecRequest {
                    exec_id: "exec-clean-a2".to_owned(),
                    attempt_iso: "iso-clean-a2".to_owned(),
                    cwd: work_dir.clone(),
                    targets: vec!["//smoke:ok".to_owned()],
                },
            )
            .await;
            assert_eq!(re_status, StatusCode::SERVICE_UNAVAILABLE);

            // Restore write permission so TempDir cleans up cleanly.
            let _ = fs::set_permissions(
                work_dir.join("buck-out/iso-clean-a/locked"),
                fs::Permissions::from_mode(0o700),
            );
        }

        // Case B: `<state_root>/<attempt_iso>` deletion failure (even when exit code == 0).
        {
            let tmp = TempDir::new().expect("tmp B");
            let state_root = tmp.path().join("state");
            let work_dir = tmp.path().join("work");
            fs::create_dir_all(&work_dir).expect("mkdir work");

            let stub = write_executable_script(
                tmp.path(),
                "stub_ok_b.sh",
                r#"#!/bin/sh
set -eu
mkdir -p "buck-out/$ORION_ATTEMPT_ISO"
echo "artifact" > "buck-out/$ORION_ATTEMPT_ISO/out.txt"
mkdir -p "$HOME/locked"
echo "home" > "$HOME/locked/home.txt"
chmod 0500 "$HOME/locked"
exit 0
"#,
            );

            let mut cfg = Buck2AgentConfig::new(state_root.clone());
            cfg.buck2_bin = stub.clone();
            if is_root {
                cfg.test_hooks = Some(Arc::new(Buck2AgentTestHooks {
                    fail_state_home_cleanup: true,
                    ..Default::default()
                }));
            }
            let agent = Buck2Agent::start(cfg).expect("start B");
            let router = agent.clone().router();

            let req = AgentExecRequest {
                exec_id: "exec-clean-b".to_owned(),
                attempt_iso: "iso-clean-b".to_owned(),
                cwd: work_dir.clone(),
                targets: vec!["//smoke:ok".to_owned()],
            };
            let (status, events, _) = http_exec_ndjson(&router, &req).await;
            assert_eq!(status, StatusCode::OK);
            match events.last() {
                Some(AgentExecEvent::Exit {
                    success,
                    exit_code,
                    cleanup_ok,
                    cleanup_error,
                }) => {
                    assert!(!success, "must fail when state_root/<iso> cleanup fails");
                    assert_eq!(*exit_code, Some(0));
                    assert!(!cleanup_ok);
                    assert!(
                        cleanup_error
                            .as_deref()
                            .unwrap_or("")
                            .contains("state home"),
                        "cleanup_error={cleanup_error:?}"
                    );
                }
                other => panic!("expected Exit event, got {other:?}"),
            }
            assert!(state_root.join(AGENT_DEGRADED_FILE).exists());
            assert!(state_root.join("iso-clean-b/locked/home.txt").exists());
            assert!(inflight_exec_path(&state_root, "exec-clean-b").exists());

            // Restart agent and verify persistent `503` across restart.
            drop(router);
            drop_agent_cleanly(agent).await;
            let mut restart_cfg = Buck2AgentConfig::new(state_root.clone());
            restart_cfg.buck2_bin = stub;
            let restarted = Buck2Agent::start(restart_cfg).expect("restart B");
            let r_router = restarted.router();
            let (rh_status, _) = http_health(&r_router).await;
            assert_eq!(rh_status, StatusCode::SERVICE_UNAVAILABLE);

            let _ = fs::set_permissions(
                state_root.join("iso-clean-b/locked"),
                fs::Permissions::from_mode(0o700),
            );
        }
    }

    #[tokio::test]
    async fn pre_lock_spawner_clean_startup_cleans_orphans_and_preserves_control_files() {
        let tmp = TempDir::new().expect("tmp");
        let state_root = tmp.path().join("state");
        fs::create_dir_all(state_root.join("orphan-iso-1")).expect("orphan dir");
        fs::write(state_root.join("orphan-iso-1/data"), b"junk").expect("orphan file");
        fs::write(state_root.join("orphan-file"), b"junk").expect("orphan flat file");
        fs::write(state_root.join(RECONCILE_OWNER_FILE), b"{}").expect("control file");

        let agent = Buck2Agent::start(Buck2AgentConfig::new(state_root.clone())).expect("start");
        assert!(!state_root.join("orphan-iso-1").exists());
        assert!(!state_root.join("orphan-file").exists());
        assert!(state_root.join(RECONCILE_OWNER_FILE).exists());
        assert!(state_root.join(AGENT_INSTANCE_LOCK_FILE).exists());

        let (status, health) = http_health(&agent.router()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(health.status, "ok");
    }

    #[tokio::test]
    async fn startup_fails_when_agent_instance_lock_is_already_held() {
        let tmp = TempDir::new().expect("tmp");
        let state_root = tmp.path().join("state");
        let agent1 = Buck2Agent::start(Buck2AgentConfig::new(state_root.clone())).expect("start 1");

        let err = Buck2Agent::start(Buck2AgentConfig::new(state_root.clone()))
            .expect_err("second start must fail with EWOULDBLOCK");
        assert!(matches!(err, Buck2AgentError::InstanceLockHeld { .. }));

        drop(agent1);
        // After agent1 drops, a new agent acquires the lock cleanly.
        let _agent2 =
            Buck2Agent::start(Buck2AgentConfig::new(state_root)).expect("start after release");
    }

    #[tokio::test]
    async fn startup_orphan_cleanup_failure_persists_agent_degraded_and_returns_503() {
        let tmp = TempDir::new().expect("tmp");
        let state_root = tmp.path().join("state");
        fs::create_dir_all(state_root.join("orphan-dir")).expect("orphan dir");

        let mut cfg = Buck2AgentConfig::new(state_root.clone());
        cfg.test_hooks = Some(Arc::new(Buck2AgentTestHooks {
            fail_orphan_cleanup: true,
            ..Default::default()
        }));
        let agent = Buck2Agent::start(cfg).expect("start degraded");
        assert!(state_root.join(AGENT_DEGRADED_FILE).exists());
        let (status, health) = http_health(&agent.router()).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(health.status, "degraded");
    }

    #[tokio::test]
    async fn startup_corrupt_agent_degraded_json_stays_degraded_503() {
        let tmp = TempDir::new().expect("tmp");
        let state_root = tmp.path().join("state");
        fs::create_dir_all(&state_root).expect("mkdir");
        fs::write(state_root.join(AGENT_DEGRADED_FILE), b"{not valid json").expect("write corrupt");

        let agent = Buck2Agent::start(Buck2AgentConfig::new(state_root)).expect("start");
        let (status, health) = http_health(&agent.router()).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            health
                .reason
                .as_deref()
                .unwrap_or("")
                .contains("corrupt .agent_degraded.json")
        );
    }

    #[tokio::test]
    async fn health_returns_200_when_healthy_and_503_when_degraded() {
        let tmp = TempDir::new().expect("tmp");
        let state_root = tmp.path().join("state");
        let agent = Buck2Agent::start(Buck2AgentConfig::new(state_root.clone())).expect("start");
        let router = agent.clone().router();
        let (s1, h1) = http_health(&router).await;
        assert_eq!(s1, StatusCode::OK);
        assert_eq!(h1.status, "ok");

        persist_degraded_record_under_recovery_lock(
            &state_root,
            &AgentDegradedRecord {
                schema_version: AGENT_DEGRADED_SCHEMA_VERSION,
                reason: "manual test degraded".to_owned(),
                preserved_paths: vec![],
                recorded_at_utc: now_rfc3339_utc(),
            },
        )
        .expect("persist degraded");

        let (s2, h2) = http_health(&router).await;
        assert_eq!(s2, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(h2.status, "degraded");
    }

    #[tokio::test]
    async fn exec_streams_stdout_stderr_and_cleans_both_dirs_and_inflight_on_success() {
        let tmp = TempDir::new().expect("tmp");
        let state_root = tmp.path().join("state");
        let work_dir = tmp.path().join("work");
        fs::create_dir_all(&work_dir).expect("mkdir work");

        let stub = write_executable_script(
            tmp.path(),
            "stub_stream.sh",
            r#"#!/bin/sh
set -eu
mkdir -p "buck-out/$ORION_ATTEMPT_ISO"
echo "built" > "buck-out/$ORION_ATTEMPT_ISO/bin"
echo "home_file" > "$HOME/buckd.state"
echo "stdout-line-1"
echo "stderr-line-1" >&2
echo "ARGS=$*"
exit 0
"#,
        );

        let mut cfg = Buck2AgentConfig::new(state_root.clone());
        cfg.buck2_bin = stub;
        let agent = Buck2Agent::start(cfg).expect("start");
        let router = agent.router();

        let req = AgentExecRequest {
            exec_id: "exec-ok-01".to_owned(),
            attempt_iso: "iso-ok-01".to_owned(),
            cwd: work_dir.clone(),
            targets: vec!["//smoke:ok".to_owned(), "//smoke:extra".to_owned()],
        };
        let (status, events, _) = http_exec_ndjson(&router, &req).await;
        assert_eq!(status, StatusCode::OK);

        let stdout: String = events
            .iter()
            .filter_map(|e| match e {
                AgentExecEvent::Stdout { data } => Some(data.as_str()),
                _ => None,
            })
            .collect();
        let stderr: String = events
            .iter()
            .filter_map(|e| match e {
                AgentExecEvent::Stderr { data } => Some(data.as_str()),
                _ => None,
            })
            .collect();
        assert!(stdout.contains("stdout-line-1"), "stdout={stdout}");
        assert!(
            stdout.contains(
                "ARGS=--isolation-dir iso-ok-01 build --no-buckd --console=simple -- //smoke:ok //smoke:extra"
            ),
            "stdout={stdout}"
        );
        assert!(stderr.contains("stderr-line-1"), "stderr={stderr}");
        assert!(matches!(
            events.last(),
            Some(AgentExecEvent::Exit {
                success: true,
                exit_code: Some(0),
                cleanup_ok: true,
                cleanup_error: None
            })
        ));

        // Both dirs and inflight marker must be cleaned up.
        assert!(!work_dir.join("buck-out/iso-ok-01").exists());
        assert!(!state_root.join("iso-ok-01").exists());
        assert!(!inflight_exec_path(&state_root, "exec-ok-01").exists());
    }

    #[tokio::test]
    async fn exec_nonzero_exit_still_cleans_both_dirs_and_emits_cleanup_ok_true() {
        let tmp = TempDir::new().expect("tmp");
        let state_root = tmp.path().join("state");
        let work_dir = tmp.path().join("work");
        fs::create_dir_all(&work_dir).expect("mkdir work");

        let stub = write_executable_script(
            tmp.path(),
            "stub_fail.sh",
            r#"#!/bin/sh
mkdir -p "buck-out/$ORION_ATTEMPT_ISO"
echo "partial" > "buck-out/$ORION_ATTEMPT_ISO/partial.o"
echo "home" > "$HOME/tmp"
echo "compile error" >&2
exit 3
"#,
        );

        let mut cfg = Buck2AgentConfig::new(state_root.clone());
        cfg.buck2_bin = stub;
        let agent = Buck2Agent::start(cfg).expect("start");
        let router = agent.router();

        let (status, events, _) = http_exec_ndjson(
            &router,
            &AgentExecRequest {
                exec_id: "exec-fail-01".to_owned(),
                attempt_iso: "iso-fail-01".to_owned(),
                cwd: work_dir.clone(),
                targets: vec!["//smoke:fail".to_owned()],
            },
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(matches!(
            events.last(),
            Some(AgentExecEvent::Exit {
                success: false,
                exit_code: Some(3),
                cleanup_ok: true,
                cleanup_error: None
            })
        ));
        assert!(!work_dir.join("buck-out/iso-fail-01").exists());
        assert!(!state_root.join("iso-fail-01").exists());
        assert!(!inflight_exec_path(&state_root, "exec-fail-01").exists());
    }

    #[tokio::test]
    async fn exec_env_sets_exclusive_home_and_exec_id_without_shell_injection() {
        let tmp = TempDir::new().expect("tmp");
        let state_root = tmp.path().join("state");
        let work_dir = tmp.path().join("work");
        fs::create_dir_all(&work_dir).expect("mkdir work");

        let stub = write_executable_script(
            tmp.path(),
            "stub_env.sh",
            r#"#!/bin/sh
printf 'HOME=%s\nID=%s\nLAST=%s\n' "$HOME" "$ORION_EXEC_ID" "${@: -1}"
"#,
        );

        let mut cfg = Buck2AgentConfig::new(state_root.clone());
        cfg.buck2_bin = stub;
        let agent = Buck2Agent::start(cfg).expect("start");
        let rx = agent
            .start_exec(AgentExecRequest {
                exec_id: "exec-env-01".to_owned(),
                attempt_iso: "iso-env-01".to_owned(),
                cwd: work_dir,
                // Target containing shell metacharacters that must be passed verbatim via execve.
                targets: vec!["//smoke:$(echo_pwned);id".to_owned()],
            })
            .await
            .expect("start_exec");

        let events = collect_events(rx).await;
        let stdout: String = events
            .iter()
            .filter_map(|e| match e {
                AgentExecEvent::Stdout { data } => Some(data.as_str()),
                _ => None,
            })
            .collect();
        let expected_home = format!("HOME={}", state_root.join("iso-env-01").display());
        assert!(stdout.contains(&expected_home), "stdout={stdout}");
        assert!(stdout.contains("ID=exec-env-01"), "stdout={stdout}");
        assert!(
            stdout.contains("LAST=//smoke:$(echo_pwned);id"),
            "stdout={stdout}"
        );
    }

    #[tokio::test]
    async fn exec_rejects_invalid_cwd_empty_targets_and_duplicate_exec_id() {
        let tmp = TempDir::new().expect("tmp");
        let state_root = tmp.path().join("state");
        let work_dir = tmp.path().join("work");
        fs::create_dir_all(&work_dir).expect("mkdir work");

        let stub = write_executable_script(tmp.path(), "stub_sleep.sh", "#!/bin/sh\nsleep 0.3\n");
        let mut cfg = Buck2AgentConfig::new(state_root);
        cfg.buck2_bin = stub;
        let agent = Buck2Agent::start(cfg).expect("start");
        let router = agent.clone().router();

        // Relative cwd rejected
        let (s_rel, _, _) = http_exec_ndjson(
            &router,
            &AgentExecRequest {
                exec_id: "exec-rel".to_owned(),
                attempt_iso: "iso-rel".to_owned(),
                cwd: PathBuf::from("relative/path"),
                targets: vec!["//smoke:ok".to_owned()],
            },
        )
        .await;
        assert_eq!(s_rel, StatusCode::BAD_REQUEST);

        // Empty targets rejected
        let (s_empty, _, _) = http_exec_ndjson(
            &router,
            &AgentExecRequest {
                exec_id: "exec-empty".to_owned(),
                attempt_iso: "iso-empty".to_owned(),
                cwd: work_dir.clone(),
                targets: vec![],
            },
        )
        .await;
        assert_eq!(s_empty, StatusCode::BAD_REQUEST);

        // Duplicate active exec_id rejected with 409
        let rx = agent
            .start_exec(AgentExecRequest {
                exec_id: "exec-dup".to_owned(),
                attempt_iso: "iso-dup".to_owned(),
                cwd: work_dir.clone(),
                targets: vec!["//smoke:ok".to_owned()],
            })
            .await
            .expect("first start");
        let (s_dup, _, _) = http_exec_ndjson(
            &router,
            &AgentExecRequest {
                exec_id: "exec-dup".to_owned(),
                attempt_iso: "iso-dup-2".to_owned(),
                cwd: work_dir.clone(),
                targets: vec!["//smoke:ok".to_owned()],
            },
        )
        .await;
        assert_eq!(s_dup, StatusCode::CONFLICT);

        // Distinct exec_id reusing the same active attempt_iso MUST also be rejected with 409!
        let (s_dup_iso, _, raw_dup_iso) = http_exec_ndjson(
            &router,
            &AgentExecRequest {
                exec_id: "exec-dup-different-id".to_owned(),
                attempt_iso: "iso-dup".to_owned(),
                cwd: work_dir,
                targets: vec!["//smoke:ok".to_owned()],
            },
        )
        .await;
        assert_eq!(s_dup_iso, StatusCode::CONFLICT);
        assert!(
            raw_dup_iso.contains("DUPLICATE_ATTEMPT_ISO"),
            "body={raw_dup_iso}"
        );
        let _ = collect_events(rx).await;
    }

    #[tokio::test]
    async fn exec_failure_reports_errno_via_err_pipe_and_cleans_up_cleanly() {
        let tmp = TempDir::new().expect("tmp");
        let state_root = tmp.path().join("state");
        let work_dir = tmp.path().join("work");
        fs::create_dir_all(&work_dir).expect("mkdir work");

        let mut cfg = Buck2AgentConfig::new(state_root.clone());
        cfg.buck2_bin = tmp.path().join("nonexistent-buck2-binary");
        let agent = Buck2Agent::start(cfg).expect("start");

        let rx = agent
            .start_exec(AgentExecRequest {
                exec_id: "exec-enoent".to_owned(),
                attempt_iso: "iso-enoent".to_owned(),
                cwd: work_dir,
                targets: vec!["//smoke:ok".to_owned()],
            })
            .await
            .expect("start_exec");
        let events = collect_events(rx).await;
        let stderr: String = events
            .iter()
            .filter_map(|e| match e {
                AgentExecEvent::Stderr { data } => Some(data.as_str()),
                _ => None,
            })
            .collect();
        assert!(stderr.contains("execve failed"), "stderr={stderr}");
        assert!(matches!(
            events.last(),
            Some(AgentExecEvent::Exit {
                success: false,
                exit_code: Some(127),
                cleanup_ok: true,
                cleanup_error: None
            })
        ));
        assert!(!state_root.join(AGENT_DEGRADED_FILE).exists());
        assert!(!state_root.join("iso-enoent").exists());
    }

    #[tokio::test]
    async fn test_m_pre_exit_gate_pauses_in_reserved_spawning_and_internal_handshake_timeout_degrades()
     {
        let tmp = TempDir::new().expect("tmp");
        let state_root = tmp.path().join("state");
        let work_dir = tmp.path().join("work");
        fs::create_dir_all(&work_dir).expect("mkdir work");
        let stub = write_executable_script(tmp.path(), "stub.sh", "#!/bin/sh\nexit 0\n");

        let (mn_r, mn_w) = create_cloexec_pipe().expect("m notify");
        let (mr_r, mr_w) = create_cloexec_pipe().expect("m release");

        let hooks = Arc::new(Buck2AgentTestHooks {
            m_pre_exit_gate: StdMutex::new(Some((mn_w, mr_r))),
            ..Default::default()
        });
        let mut cfg = Buck2AgentConfig::new(state_root.clone());
        cfg.buck2_bin = stub;
        cfg.handshake_timeout = Duration::from_millis(250);
        cfg.test_hooks = Some(hooks);
        let agent = Buck2Agent::start(cfg).expect("start");

        let rx = agent
            .start_exec(AgentExecRequest {
                exec_id: "exec-m-timeout".to_owned(),
                attempt_iso: "iso-m-timeout".to_owned(),
                cwd: work_dir,
                targets: vec!["//smoke:ok".to_owned()],
            })
            .await
            .expect("start_exec");

        // Receive `(m_pid, child_pid)` while M is paused before `_exit(0)`.
        let mn_r_raw = mn_r.as_raw_fd();
        let mut buf = [0u8; 8];
        let got =
            tokio::task::spawn_blocking(move || read_exact_raw(mn_r_raw, &mut buf).then_some(buf))
                .await
                .expect("join")
                .expect("m gate msg");
        let m_pid = i32::from_le_bytes([got[0], got[1], got[2], got[3]]);
        let child_pid = i32::from_le_bytes([got[4], got[5], got[6], got[7]]);
        assert!(m_pid > 0 && child_pid > 0);
        assert_eq!(
            agent.exec_lifecycle("exec-m-timeout").await,
            Some(ExecLifecycle::ReservedSpawning)
        );

        // Do NOT release M: internal `handshake_timeout` MUST degrade without treating ESRCH as
        // stopped, close `go_w`, persist `.agent_degraded.json`, and preserve state!
        let events = collect_events(rx).await;
        assert!(matches!(
            events.last(),
            Some(AgentExecEvent::Exit {
                success: false,
                cleanup_ok: false,
                ..
            })
        ));
        assert!(state_root.join(AGENT_DEGRADED_FILE).exists());
        assert!(state_root.join("iso-m-timeout").exists());
        assert!(inflight_exec_path(&state_root, "exec-m-timeout").exists());

        // Release M now and clean up child (which will see EOF on closed go_w and exit 125).
        let _ = write_all_raw(mr_w.as_raw_fd(), b"R");
        drop(mr_w);
        drop(mn_r);
        sleep(Duration::from_millis(50)).await;
        unsafe {
            let mut st = 0;
            let _ = libc::waitpid(child_pid, &mut st, libc::WNOHANG);
        }
    }

    #[tokio::test]
    async fn test_pre_setpgid_gate_asserts_pgrp_differs_and_internal_timeout_and_cancel_degrade() {
        // Subcase 1: Internal `handshake_timeout` while child is SIGSTOPped (`'T'`) in
        // `HandshakePending` BEFORE `setpgid(0, 0)` and `'P'`.
        for mode in ["timeout", "internal_cancel"] {
            let tmp = TempDir::new().expect("tmp");
            let state_root = tmp.path().join("state");
            let work_dir = tmp.path().join("work");
            fs::create_dir_all(&work_dir).expect("mkdir work");
            let stub = write_executable_script(tmp.path(), "stub.sh", "#!/bin/sh\nexit 0\n");

            let (mn_r, mn_w) = create_cloexec_pipe().expect("m notify");
            let (mr_r, mr_w) = create_cloexec_pipe().expect("m release");
            let (pn_r, pn_w) = create_cloexec_pipe().expect("pgid notify");
            let (pr_r, pr_w) = create_cloexec_pipe().expect("pgid release");

            let hooks = Arc::new(Buck2AgentTestHooks {
                m_pre_exit_gate: StdMutex::new(Some((mn_w, mr_r))),
                pre_setpgid_gate: StdMutex::new(Some((pn_w, pr_r))),
                ..Default::default()
            });
            let mut cfg = Buck2AgentConfig::new(state_root.clone());
            cfg.buck2_bin = stub;
            cfg.handshake_timeout = if mode == "timeout" {
                Duration::from_millis(300)
            } else {
                Duration::from_secs(5)
            };
            cfg.test_hooks = Some(hooks);
            let agent = Buck2Agent::start(cfg).expect("start");

            let exec_id = format!("exec-pgid-{mode}");
            let iso = format!("iso-pgid-{mode}");
            let rx = agent
                .start_exec(AgentExecRequest {
                    exec_id: exec_id.clone(),
                    attempt_iso: iso.clone(),
                    cwd: work_dir,
                    targets: vec!["//smoke:ok".to_owned()],
                })
                .await
                .expect("start_exec");

            // Confirm M blocked and child sent `'B'` before `setpgid(0, 0)`.
            let mn_raw = mn_r.as_raw_fd();
            let mut m_buf = [0u8; 8];
            let m_got = tokio::task::spawn_blocking(move || {
                read_exact_raw(mn_raw, &mut m_buf).then_some(m_buf)
            })
            .await
            .expect("join m")
            .expect("m gate");
            let child_pid = i32::from_le_bytes([m_got[4], m_got[5], m_got[6], m_got[7]]);

            let pn_raw = pn_r.as_raw_fd();
            let b = tokio::task::spawn_blocking(move || {
                wait_read_one_byte_blocking(pn_raw, Duration::from_secs(3))
            })
            .await
            .expect("join pn")
            .expect("read 'B'");
            assert_eq!(b, Some(b'B'));

            // Assert `pgrp != child_pid` (and note `kill(-child_pid, 0)` would falsely say ESRCH!).
            let st_before = read_proc_stat(child_pid).expect("stat before");
            assert_ne!(st_before.pgrp, child_pid);

            // Release M -> agent transitions to `HandshakePending { child_pid }`.
            write_all_raw(mr_w.as_raw_fd(), b"R").expect("release M");
            drop(mr_w);
            drop(mn_r);
            let dl = Instant::now() + Duration::from_secs(3);
            while agent.exec_lifecycle(&exec_id).await
                != Some(ExecLifecycle::HandshakePending { child_pid })
            {
                assert!(Instant::now() < dl, "never entered HandshakePending");
                sleep(Duration::from_millis(5)).await;
            }

            // SIGSTOP child and confirm `/proc/<child_pid>/stat` state == `'T'`.
            unsafe {
                assert_eq!(libc::kill(child_pid, libc::SIGSTOP), 0);
            }
            let stopped = wait_for_proc_state(child_pid, 'T', Duration::from_secs(2)).await;
            assert_eq!(stopped.state, 'T');
            assert_ne!(stopped.pgrp, child_pid);

            if mode == "internal_cancel" {
                assert!(agent.trigger_internal_cancel(&exec_id).await);
            }

            let events = collect_events(rx).await;
            assert!(matches!(
                events.last(),
                Some(AgentExecEvent::Exit {
                    success: false,
                    cleanup_ok: false,
                    ..
                })
            ));
            assert!(state_root.join(AGENT_DEGRADED_FILE).exists());
            assert!(state_root.join(&iso).exists());
            assert!(inflight_exec_path(&state_root, &exec_id).exists());

            // Cleanup SIGSTOPped child cleanly.
            drop(pr_w);
            drop(pn_r);
            unsafe {
                let _ = libc::kill(child_pid, libc::SIGKILL);
                let _ = libc::kill(child_pid, libc::SIGCONT);
                let mut st = 0;
                let _ = libc::waitpid(child_pid, &mut st, 0);
            }
        }
    }

    #[test]
    fn sigstop_child_and_sigkill_agent_allows_immediate_lockless_restart() {
        const HELPER_ENV: &str = "ORION_BUCK2_AGENT_SIGKILL_HELPER_STATE";
        if let Ok(helper_state) = std::env::var(HELPER_ENV) {
            // Helper child process: start real Buck2Agent with `m_pre_exit_gate` +
            // `pre_setpgid_gate`, pause child strictly AFTER `fork()` and BEFORE `setpgid`/`'G'`/
            // `execve`, print `READY_CHILD_PID=<child_pid>`, and block holding
            // `.agent_instance.lock` until parent SIGKILLs us!
            let state_root = PathBuf::from(helper_state);
            let work_dir = state_root.parent().expect("parent").join("work");
            let stub = state_root.parent().expect("parent").join("stub_long.sh");
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("rt");
            rt.block_on(async move {
                let (mn_r, mn_w) = create_cloexec_pipe().expect("m notify");
                let (mr_r, mr_w) = create_cloexec_pipe().expect("m release");
                let (pn_r, pn_w) = create_cloexec_pipe().expect("pgid notify");
                let (pr_r, _pr_w) = create_cloexec_pipe().expect("pgid release");

                let mut cfg = Buck2AgentConfig::new(state_root);
                cfg.buck2_bin = stub;
                cfg.handshake_timeout = Duration::from_secs(60);
                cfg.test_hooks = Some(Arc::new(Buck2AgentTestHooks {
                    m_pre_exit_gate: StdMutex::new(Some((mn_w, mr_r))),
                    pre_setpgid_gate: StdMutex::new(Some((pn_w, pr_r))),
                    ..Default::default()
                }));
                let agent = Buck2Agent::start(cfg).expect("helper start agent");
                let _rx = agent
                    .start_exec(AgentExecRequest {
                        exec_id: "exec-sigkill-01".to_owned(),
                        attempt_iso: "iso-sigkill-01".to_owned(),
                        cwd: work_dir,
                        targets: vec!["//smoke:ok".to_owned()],
                    })
                    .await
                    .expect("helper start_exec");

                let mn_raw = mn_r.as_raw_fd();
                let m_buf = tokio::task::spawn_blocking(move || {
                    let mut buf = [0u8; 8];
                    read_exact_raw(mn_raw, &mut buf).then_some(buf)
                })
                .await
                .expect("join m read")
                .expect("read (m_pid, child_pid)");
                let child_pid = i32::from_le_bytes([m_buf[4], m_buf[5], m_buf[6], m_buf[7]]);

                // Wait for child to hit pre-setpgid gate (`'B'`) strictly before `'G'`/`execve`.
                let pn_raw = pn_r.as_raw_fd();
                let b = tokio::task::spawn_blocking(move || {
                    wait_read_one_byte_blocking(pn_raw, Duration::from_secs(3))
                })
                .await
                .expect("join pn read")
                .expect("read 'B'");
                assert_eq!(b, Some(b'B'));

                // Release M so spawner reaps M and child is reparented to agent in
                // `HandshakePending` (still BEFORE `setpgid`, `'P'`, and `'G'`).
                write_all_raw(mr_w.as_raw_fd(), b"R").expect("release M");
                drop(mr_w);
                drop(mn_r);

                let dl = Instant::now() + Duration::from_secs(5);
                while agent.exec_lifecycle("exec-sigkill-01").await
                    != Some(ExecLifecycle::HandshakePending { child_pid })
                {
                    assert!(
                        Instant::now() < dl,
                        "helper exec never reached HandshakePending"
                    );
                    sleep(Duration::from_millis(5)).await;
                }
                println!("READY_CHILD_PID={child_pid}");
                let _ = io::stdout().flush();
                // Keep `_pr_w` open and hold `.agent_instance.lock` until SIGKILLed by parent.
                sleep(Duration::from_secs(60)).await;
            });
            return;
        }

        let tmp = TempDir::new().expect("tmp");
        let state_root = tmp.path().join("state");
        let work_dir = tmp.path().join("work");
        fs::create_dir_all(&work_dir).expect("mkdir work");
        let _stub = write_executable_script(tmp.path(), "stub_long.sh", "#!/bin/sh\nsleep 60\n");

        let exe = std::env::current_exe().expect("current_exe");
        let mut child = std::process::Command::new(exe)
            .arg("--exact")
            .arg("executor::buck2_agent::tests::sigstop_child_and_sigkill_agent_allows_immediate_lockless_restart")
            .arg("--nocapture")
            .env(HELPER_ENV, &state_root)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .expect("spawn helper agent process");

        let agent_proc_pid = child.id() as i32;
        let stdout = child.stdout.take().expect("stdout");
        let reader = io::BufReader::new(stdout);
        let mut build_child_pid: Option<i32> = None;
        for line in io::BufRead::lines(reader) {
            let line = line.expect("read helper line");
            if let Some(rest) = line.strip_prefix("READY_CHILD_PID=") {
                build_child_pid = Some(rest.trim().parse::<i32>().expect("parse child pid"));
                break;
            }
        }
        let build_pid = build_child_pid.expect("helper must emit READY_CHILD_PID");

        // 1. SIGSTOP the forked child strictly BEFORE `'G'` / `execve` and wait until
        //    `/proc/<build_pid>/stat` shows `'T'` (and confirm `pgrp != build_pid`).
        unsafe {
            assert_eq!(libc::kill(build_pid, libc::SIGSTOP), 0);
        }
        let dl = Instant::now() + Duration::from_secs(3);
        loop {
            if let Ok(info) = read_proc_stat(build_pid)
                && info.state == 'T'
            {
                assert_ne!(
                    info.pgrp, build_pid,
                    "child must still be in pre-setpgid / pre-'G' window"
                );
                break;
            }
            assert!(Instant::now() < dl, "build child did not enter 'T'");
            std::thread::sleep(Duration::from_millis(10));
        }

        // 2. SIGKILL the agent process while its post-fork pre-'G' child is still alive and
        //    SIGSTOPped!
        unsafe {
            assert_eq!(libc::kill(agent_proc_pid, libc::SIGKILL), 0);
        }
        let _ = child.wait();

        // 3. Immediately restart a new Buck2Agent in the same `state_root` — MUST acquire
        //    `.agent_instance.lock` with ZERO EWOULDBLOCK because PreLockSpawner never inherited
        //    the lock!
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        rt.block_on(async {
            let restarted = Buck2Agent::start(Buck2AgentConfig::new(state_root.clone()))
                .expect("restarted agent MUST immediately acquire .agent_instance.lock");
            assert!(
                state_root.join(AGENT_DEGRADED_FILE).exists(),
                "restarted agent must convert leftover spawning inflight to .agent_degraded.json"
            );
            let (status, _) = http_health(&restarted.router()).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        });

        // Clean up the SIGSTOPped child.
        unsafe {
            let _ = libc::kill(build_pid, libc::SIGKILL);
            let _ = libc::kill(build_pid, libc::SIGCONT);
        }
    }

    #[tokio::test]
    async fn post_exit_lingering_descendant_past_timeout_persists_degraded_and_skips_cleanup() {
        let tmp = TempDir::new().expect("tmp");
        let state_root = tmp.path().join("state");
        let work_dir = tmp.path().join("work");
        fs::create_dir_all(&work_dir).expect("mkdir work");

        // Leader spawns a background grandchild that KEEPS stdout and stderr OPEN and sleeps, then
        // leader exits 0 immediately! Post-exit confirmation MUST still time out and degrade
        // rather than hanging on pipe EOF.
        let stub = write_executable_script(
            tmp.path(),
            "stub_linger.sh",
            r#"#!/bin/sh
mkdir -p "buck-out/$ORION_ATTEMPT_ISO"
echo "keep" > "buck-out/$ORION_ATTEMPT_ISO/keep.txt"
(sleep 30 &)
echo "leader-exiting"
exit 0
"#,
        );

        let mut cfg = Buck2AgentConfig::new(state_root.clone());
        cfg.buck2_bin = stub;
        cfg.post_exit_pgid_timeout = Duration::from_millis(250);
        let agent = Buck2Agent::start(cfg).expect("start");

        let started = Instant::now();
        let rx = agent
            .start_exec(AgentExecRequest {
                exec_id: "exec-linger-01".to_owned(),
                attempt_iso: "iso-linger-01".to_owned(),
                cwd: work_dir.clone(),
                targets: vec!["//smoke:ok".to_owned()],
            })
            .await
            .expect("start_exec");
        let events = tokio::time::timeout(Duration::from_secs(3), collect_events(rx))
            .await
            .expect("lingering descendant keeping stdout/stderr open must NOT hang past timeout");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "post-exit confirmation must be bounded even when descendant holds pipes open"
        );
        match events.last() {
            Some(AgentExecEvent::Exit {
                success,
                cleanup_ok,
                cleanup_error,
                ..
            }) => {
                assert!(!success);
                assert!(!cleanup_ok);
                assert!(
                    cleanup_error
                        .as_deref()
                        .unwrap_or("")
                        .contains("process group stop confirmation failed"),
                    "cleanup_error={cleanup_error:?}"
                );
            }
            other => panic!("expected degraded Exit, got {other:?}"),
        }
        assert!(state_root.join(AGENT_DEGRADED_FILE).exists());
        assert!(
            work_dir.join("buck-out/iso-linger-01/keep.txt").exists(),
            "buck-out dir must be preserved when pgid stop is unconfirmed"
        );

        // Clean up the lingering grandchild using its recorded pgid from inflight file.
        if let Ok(bytes) = fs::read(inflight_exec_path(&state_root, "exec-linger-01"))
            && let Ok(rec) = serde_json::from_slice::<InflightExecRecord>(&bytes)
            && let Some(pgid) = rec.pgid
        {
            unsafe {
                let _ = libc::kill(-pgid, libc::SIGKILL);
                let mut st = 0;
                while libc::waitpid(-pgid, &mut st, libc::WNOHANG) > 0 {}
            }
        }
    }

    #[tokio::test]
    async fn slow_consumer_backpressure_does_not_degrade_and_exit_is_strictly_last() {
        let tmp = TempDir::new().expect("tmp");
        let state_root = tmp.path().join("state");
        let work_dir = tmp.path().join("work");
        fs::create_dir_all(&work_dir).expect("mkdir work");

        // Emit 70 distinct chunks totaling ~35 KiB (< 64 KiB kernel pipe buffer) spaced slightly so
        // `pump_pipe_to_events` queues 64 events into the bounded mpsc channel, blocks inside
        // `tx.send(ev).await` on chunk #65, and the remaining ~5 chunks sit in the kernel pipe
        // buffer so the child exits 0 and reaches `ESRCH` BEFORE the consumer reads anything!
        let stub = write_executable_script(
            tmp.path(),
            "stub_burst.sh",
            r#"#!/bin/sh
set -eu
mkdir -p "buck-out/$ORION_ATTEMPT_ISO"
echo "artifact" > "buck-out/$ORION_ATTEMPT_ISO/a.out"
echo "home" > "$HOME/h.txt"
i=1
pad=$(printf '%0480d' 0)
while [ "$i" -le 70 ]; do
    printf 'CHUNK_%02d_%s\n' "$i" "$pad"
    sleep 0.005
    i=$((i + 1))
done
exit 0
"#,
        );

        let esrch_notify = Arc::new(tokio::sync::Notify::new());
        let esrch_waiter = esrch_notify.notified();
        tokio::pin!(esrch_waiter);
        esrch_waiter.as_mut().enable();

        let mut cfg = Buck2AgentConfig::new(state_root.clone());
        cfg.buck2_bin = stub;
        cfg.test_hooks = Some(Arc::new(Buck2AgentTestHooks {
            pgid_esrch_notified: Some(Arc::clone(&esrch_notify)),
            ..Default::default()
        }));
        let agent = Buck2Agent::start(cfg).expect("start");

        let mut rx = agent
            .start_exec(AgentExecRequest {
                exec_id: "exec-slow-01".to_owned(),
                attempt_iso: "iso-slow-01".to_owned(),
                cwd: work_dir.clone(),
                targets: vec!["//smoke:ok".to_owned()],
            })
            .await
            .expect("start_exec");

        // 1. Deterministically synchronize on `ESRCH` while consuming NOTHING from `rx`.
        tokio::time::timeout(Duration::from_secs(5), esrch_waiter)
            .await
            .expect("child must exit and reach ESRCH even while consumer has not read");
        assert_eq!(
            rx.len(),
            NDJSON_CHANNEL_CAPACITY,
            "mpsc channel must be completely full (64/64) so stdout pump is blocked in tx.send() post-ESRCH"
        );

        // 2. Hold the pump blocked inside `tx.send(ev).await` for 2.3s (> PIPE_EOF_AFTER_ESRCH_TIMEOUT
        //    = 2s) AFTER `ESRCH` has already fired!
        sleep(Duration::from_millis(2300)).await;

        // 3. Resume consumption and verify all 70 chunks arrive, clean exit & cleanup, zero degrade.
        let mut events = Vec::new();
        while let Some(ev) = rx.recv().await {
            events.push(ev);
        }

        let all_stdout: String = events
            .iter()
            .filter_map(|e| match e {
                AgentExecEvent::Stdout { data } => Some(data.as_str()),
                _ => None,
            })
            .collect();
        let pad = "0".repeat(480);
        let expected_lines: Vec<String> = (1..=70).map(|i| format!("CHUNK_{i:02}_{pad}")).collect();
        let actual_lines: Vec<&str> = all_stdout.lines().collect();
        assert_eq!(
            actual_lines,
            expected_lines
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            "all 70 chunks must arrive exactly once and in order"
        );

        // Verify `Exit` appears EXACTLY once and is strictly the last event (no output after Exit).
        let exit_indices: Vec<usize> = events
            .iter()
            .enumerate()
            .filter_map(|(idx, e)| matches!(e, AgentExecEvent::Exit { .. }).then_some(idx))
            .collect();
        assert_eq!(exit_indices, vec![events.len() - 1]);
        assert!(
            matches!(
                events.last(),
                Some(AgentExecEvent::Exit {
                    success: true,
                    exit_code: Some(0),
                    cleanup_ok: true,
                    cleanup_error: None
                })
            ),
            "slow consumer blocked post-ESRCH must NOT degrade a clean build, got {:?}",
            events.last()
        );
        assert!(
            !state_root.join(AGENT_DEGRADED_FILE).exists(),
            "slow consumer must not persist .agent_degraded.json"
        );
        assert!(!work_dir.join("buck-out/iso-slow-01").exists());
        assert!(!state_root.join("iso-slow-01").exists());
        assert!(!inflight_exec_path(&state_root, "exec-slow-01").exists());
        let (h_status, _) = http_health(&agent.router()).await;
        assert_eq!(h_status, StatusCode::OK);
    }

    #[test]
    fn proc_stat_parser_handles_parentheses_and_spaces_in_comm() {
        let sample = "12345 (my (weird) proc) T 100 12345 100 0 -1 4194304 1 0 0 0 0 0 0 0 20 0 1 0 987654 1000 1 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0\n";
        let info = parse_proc_stat(sample).expect("parse stat");
        assert_eq!(info.state, 'T');
        assert_eq!(info.ppid, 100);
        assert_eq!(info.pgrp, 12345);
        assert_eq!(info.start_ticks, 987_654);
    }
}
