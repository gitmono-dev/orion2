use std::collections::HashMap;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::config::{DEFAULT_MIN_FREE_SPACE_BYTES, WorkspaceBackend};

pub const ATTEMPTS_DIR_NAME: &str = "attempts";
pub const AUTH_DIR_NAME: &str = "auth";
pub const ATTEMPT_SRC_DIR_NAME: &str = "src";

pub const BOOT_EPOCH_FILE: &str = ".boot_epoch";
pub const BOOT_EPOCH_LOCK_FILE: &str = ".boot_epoch.lock";
pub const DIRTY_WORKSPACES_FILE: &str = ".worker_dirty_workspaces.json";
pub const WORKER_INSTANCE_LOCK_FILE: &str = ".worker_instance.lock";
pub const WORKER_RECOVERY_LOCK_FILE: &str = ".worker_recovery.lock";

/// Control files stored inside `<work_root>/auth/` that must NEVER be deleted by orphan cleanup.
pub const RESERVED_AUTH_CONTROL_FILES: &[&str] = &[
    BOOT_EPOCH_FILE,
    BOOT_EPOCH_LOCK_FILE,
    DIRTY_WORKSPACES_FILE,
    WORKER_INSTANCE_LOCK_FILE,
    WORKER_RECOVERY_LOCK_FILE,
];

pub const DIRTY_WORKSPACES_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_MAX_CACHE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const MAX_ATTEMPT_ISO_LEN: usize = 64;
const MAX_ATTEMPT_ID_LEN: usize = 128;

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Error)]
pub enum WorkspaceError {
    #[error("workspace manager is degraded: {reason}")]
    Degraded { reason: String },
    #[error("corrupt dirty workspace marker at {path}: {reason}")]
    CorruptDirtyState { path: PathBuf, reason: String },
    #[error("resident worker instance lock is currently held at {path} (EWOULDBLOCK)")]
    WorkerInstanceActive { path: PathBuf },
    #[error("recovery precondition failed: {reason}")]
    RecoveryPreconditionFailed { reason: String },
    #[error("invalid attempt identifier or path: {reason}")]
    InvalidPath { reason: String },
    #[error(
        "insufficient free disk space at {path}: available {available_bytes} bytes < required {required_bytes} bytes"
    )]
    InsufficientSpace {
        path: PathBuf,
        available_bytes: u64,
        required_bytes: u64,
    },
    #[error("workspace I/O error ({context}): {source}")]
    Io {
        context: String,
        #[source]
        source: io::Error,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirtyWorkspaceEntry {
    pub attempt_id: String,
    pub backend: String,
    pub reason: String,
    pub recorded_at_utc: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirtyWorkspacesRecord {
    pub schema_version: u32,
    pub entries: Vec<DirtyWorkspaceEntry>,
}

impl DirtyWorkspacesRecord {
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != DIRTY_WORKSPACES_SCHEMA_VERSION {
            return Err(format!(
                "unsupported schema_version {} (expected {})",
                self.schema_version, DIRTY_WORKSPACES_SCHEMA_VERSION
            ));
        }
        if self.entries.is_empty() {
            return Err("dirty workspaces record contains zero entries".to_owned());
        }
        for (idx, entry) in self.entries.iter().enumerate() {
            if entry.attempt_id.trim().is_empty() {
                return Err(format!("entries[{idx}].attempt_id must not be empty"));
            }
            if entry.backend != WorkspaceBackend::ScorpioFs.as_str()
                && entry.backend != WorkspaceBackend::Libra.as_str()
            {
                return Err(format!(
                    "entries[{idx}].backend has invalid value '{}'",
                    entry.backend
                ));
            }
            if entry.reason.trim().is_empty() {
                return Err(format!("entries[{idx}].reason must not be empty"));
            }
            if entry.recorded_at_utc.trim().is_empty() {
                return Err(format!("entries[{idx}].recorded_at_utc must not be empty"));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptWorkspace {
    pub attempt_id: String,
    pub attempt_iso: String,
    pub attempt_dir: PathBuf,
    pub src_dir: PathBuf,
    pub auth_dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrphanCleanupReport {
    pub removed_attempts: Vec<String>,
    pub removed_auth_entries: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheEvictionReport {
    pub bytes_before: u64,
    pub bytes_after: u64,
    pub evicted_entries: Vec<String>,
}

/// Abstraction for querying available filesystem bytes before allocating an attempt workspace.
pub trait SpaceProbe: Send + Sync {
    fn available_bytes(&self, path: &Path) -> Result<u64, WorkspaceError>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct StatvfsSpaceProbe;

impl SpaceProbe for StatvfsSpaceProbe {
    fn available_bytes(&self, path: &Path) -> Result<u64, WorkspaceError> {
        let mut probe_path = path;
        while !probe_path.exists() {
            let Some(parent) = probe_path.parent() else {
                break;
            };
            probe_path = parent;
        }
        let c_path = CString::new(probe_path.as_os_str().as_bytes()).map_err(|_| {
            WorkspaceError::InvalidPath {
                reason: format!("path contains interior NUL byte: {}", probe_path.display()),
            }
        })?;
        let mut stat = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
        // SAFETY: `c_path` is a valid NUL-terminated string and `stat` is valid writable memory.
        let rc = unsafe { libc::statvfs(c_path.as_ptr(), stat.as_mut_ptr()) };
        if rc != 0 {
            return Err(WorkspaceError::Io {
                context: format!("statvfs({})", probe_path.display()),
                source: io::Error::last_os_error(),
            });
        }
        // SAFETY: `statvfs` returned 0, initializing `stat`.
        let stat = unsafe { stat.assume_init() };
        let block_size = if stat.f_frsize > 0 {
            stat.f_frsize
        } else {
            stat.f_bsize
        };
        Ok(stat.f_bavail.saturating_mul(block_size))
    }
}

/// Exclusive lifetime lock held by a running `orion-worker` instance on
/// `<work_root>/auth/.worker_instance.lock` (`O_CLOEXEC` by Rust stdlib `open`).
#[derive(Debug)]
pub struct WorkerInstanceLock {
    _guard: FileLockGuard,
    path: PathBuf,
}

impl WorkerInstanceLock {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[derive(Debug)]
struct FileLockGuard {
    _file: File,
}

impl FileLockGuard {
    fn open_lock_file(path: &Path) -> Result<File, WorkspaceError> {
        if let Some(parent) = path.parent() {
            ensure_private_dir(parent)?;
        }
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(path)
            .map_err(|source| WorkspaceError::Io {
                context: format!("open lock file {}", path.display()),
                source,
            })
    }

    fn acquire_blocking(path: &Path) -> Result<Self, WorkspaceError> {
        let file = Self::open_lock_file(path)?;
        loop {
            // SAFETY: `file` owns a live file descriptor for the duration of the call.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
            if rc == 0 {
                return Ok(Self { _file: file });
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(WorkspaceError::Io {
                context: format!("flock(LOCK_EX) on {}", path.display()),
                source: err,
            });
        }
    }

    fn try_acquire_nonblocking(path: &Path) -> Result<Self, WorkspaceError> {
        let file = Self::open_lock_file(path)?;
        loop {
            // SAFETY: `file` owns a live file descriptor for the duration of the call.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                return Ok(Self { _file: file });
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if err.kind() == io::ErrorKind::WouldBlock
                || err.raw_os_error() == Some(libc::EWOULDBLOCK)
                || err.raw_os_error() == Some(libc::EAGAIN)
            {
                return Err(WorkspaceError::WorkerInstanceActive {
                    path: path.to_path_buf(),
                });
            }
            return Err(WorkspaceError::Io {
                context: format!("flock(LOCK_EX | LOCK_NB) on {}", path.display()),
                source: err,
            });
        }
    }
}

pub struct WorkspaceManager {
    work_root: PathBuf,
    cache_root: PathBuf,
    backend: WorkspaceBackend,
    min_free_space_bytes: u64,
    max_cache_bytes: u64,
    space_probe: Arc<dyn SpaceProbe>,
    degraded_reason: Mutex<Option<String>>,
    cache_last_used: Mutex<HashMap<String, SystemTime>>,
}

impl std::fmt::Debug for WorkspaceManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceManager")
            .field("work_root", &self.work_root)
            .field("cache_root", &self.cache_root)
            .field("backend", &self.backend)
            .field("min_free_space_bytes", &self.min_free_space_bytes)
            .field("max_cache_bytes", &self.max_cache_bytes)
            .field("degraded_reason", &self.degraded_reason())
            .finish()
    }
}

impl WorkspaceManager {
    pub fn new(
        work_root: impl Into<PathBuf>,
        cache_root: impl Into<PathBuf>,
        backend: WorkspaceBackend,
    ) -> Result<Self, WorkspaceError> {
        let work_root = work_root.into();
        let cache_root = cache_root.into();
        validate_root_path("work_root", &work_root)?;
        validate_root_path("cache_root", &cache_root)?;
        Ok(Self {
            work_root,
            cache_root,
            backend,
            min_free_space_bytes: DEFAULT_MIN_FREE_SPACE_BYTES,
            max_cache_bytes: DEFAULT_MAX_CACHE_BYTES,
            space_probe: Arc::new(StatvfsSpaceProbe),
            degraded_reason: Mutex::new(None),
            cache_last_used: Mutex::new(HashMap::new()),
        })
    }

    pub fn with_min_free_space_bytes(mut self, bytes: u64) -> Self {
        self.min_free_space_bytes = bytes;
        self
    }

    pub fn with_max_cache_bytes(mut self, bytes: u64) -> Self {
        self.max_cache_bytes = bytes;
        self
    }

    pub fn with_space_probe(mut self, probe: Arc<dyn SpaceProbe>) -> Self {
        self.space_probe = probe;
        self
    }

    pub fn work_root(&self) -> &Path {
        &self.work_root
    }

    pub fn backend(&self) -> WorkspaceBackend {
        self.backend
    }

    pub fn attempts_root(&self) -> PathBuf {
        self.work_root.join(ATTEMPTS_DIR_NAME)
    }

    pub fn auth_root(&self) -> PathBuf {
        self.work_root.join(AUTH_DIR_NAME)
    }

    pub fn cache_root(&self) -> &Path {
        &self.cache_root
    }

    pub fn dirty_workspaces_path(&self) -> PathBuf {
        self.auth_root().join(DIRTY_WORKSPACES_FILE)
    }

    pub fn instance_lock_path(&self) -> PathBuf {
        self.auth_root().join(WORKER_INSTANCE_LOCK_FILE)
    }

    pub fn recovery_lock_path(&self) -> PathBuf {
        self.auth_root().join(WORKER_RECOVERY_LOCK_FILE)
    }

    pub fn is_degraded(&self) -> bool {
        self.degraded_reason().is_some()
    }

    pub fn degraded_reason(&self) -> Option<String> {
        lock_unpoisoned(&self.degraded_reason).clone()
    }

    fn set_degraded(&self, reason: impl Into<String>) {
        let mut guard = lock_unpoisoned(&self.degraded_reason);
        *guard = Some(reason.into());
    }

    fn clear_degraded_in_memory(&self) {
        let mut guard = lock_unpoisoned(&self.degraded_reason);
        *guard = None;
    }

    /// Acquires the resident worker lifetime lock `<work_root>/auth/.worker_instance.lock`
    /// non-blockingly (`LOCK_EX | LOCK_NB`). Fails closed with `WorkerInstanceActive` if another
    /// resident worker or recovery tool holds the lock.
    pub fn acquire_instance_lock(&self) -> Result<WorkerInstanceLock, WorkspaceError> {
        let path = self.instance_lock_path();
        let guard = FileLockGuard::try_acquire_nonblocking(&path)?;
        Ok(WorkerInstanceLock {
            _guard: guard,
            path,
        })
    }

    /// Reads and validates `<work_root>/auth/.worker_dirty_workspaces.json` if present.
    pub fn read_dirty_record(&self) -> Result<Option<DirtyWorkspacesRecord>, WorkspaceError> {
        read_dirty_record_from_path(&self.dirty_workspaces_path())
    }

    /// Startup orphan cleanup gate.
    ///
    /// Acquires `<work_root>/auth/.worker_recovery.lock` (`flock`) and inspects
    /// `.worker_dirty_workspaces.json` FIRST:
    /// - If the marker file is corrupt/invalid, transitions to `Degraded` and preserves all
    ///   directories under `<work_root>/attempts`.
    /// - If a valid dirty marker already exists from a previous run, remains `Degraded` and
    ///   preserves all directories under `<work_root>/attempts`.
    /// - If `agent_confirmed == false`, persists `.worker_dirty_workspaces.json` via
    ///   `fsync` + atomic `rename`, preserves `<work_root>/attempts`, and transitions to `Degraded`.
    /// - Only when `agent_confirmed == true` AND no dirty record exists are `<work_root>/attempts/*`
    ///   and non-control entries in `<work_root>/auth/*` deleted (always preserving
    ///   `.boot_epoch`, `.boot_epoch.lock`, `.worker_dirty_workspaces.json`,
    ///   `.worker_instance.lock`, and `.worker_recovery.lock`).
    pub fn cleanup_orphans(
        &self,
        agent_confirmed: bool,
    ) -> Result<OrphanCleanupReport, WorkspaceError> {
        if !agent_confirmed {
            // Fail closed on entry BEFORE any dir setup or lock acquisition so NO error can
            // ever leave the manager non-degraded on unconfirmed startup.
            self.set_degraded("startup orphan cleanup refused: buck2-agent stop/clean unconfirmed");
        }
        if let Err(err) = self.ensure_base_dirs() {
            let reason = format!("startup orphan cleanup base dir check failed: {err}");
            self.set_degraded(reason.clone());
            return Err(WorkspaceError::Degraded { reason });
        }
        let _recovery_lock = match FileLockGuard::acquire_blocking(&self.recovery_lock_path()) {
            Ok(guard) => guard,
            Err(err) => {
                let reason = format!("startup orphan cleanup recovery lock failed: {err}");
                self.set_degraded(reason.clone());
                return Err(WorkspaceError::Degraded { reason });
            }
        };

        match read_dirty_record_from_path(&self.dirty_workspaces_path()) {
            Ok(Some(record)) => {
                let reason = format!(
                    "preserved {} dirty workspace(s) recorded in {}",
                    record.entries.len(),
                    DIRTY_WORKSPACES_FILE
                );
                self.set_degraded(reason.clone());
                return Err(WorkspaceError::Degraded { reason });
            }
            Ok(None) => {}
            Err(err) => {
                self.set_degraded(err.to_string());
                return Err(err);
            }
        }

        if !agent_confirmed {
            // Fail closed immediately BEFORE any disk I/O so marker write errors can never leave
            // the manager non-degraded and open to accepting attempts.
            let base_reason =
                "startup orphan cleanup refused: buck2-agent stop/clean unconfirmed".to_owned();
            self.set_degraded(base_reason.clone());

            let existing_attempts = list_dir_entry_names(&self.attempts_root())?;
            let entries = if existing_attempts.is_empty() {
                vec![DirtyWorkspaceEntry {
                    attempt_id: "startup_unconfirmed".to_owned(),
                    backend: self.backend.as_str().to_owned(),
                    reason: "startup_agent_stop_unconfirmed".to_owned(),
                    recorded_at_utc: now_utc_rfc3339(),
                }]
            } else {
                let ts = now_utc_rfc3339();
                existing_attempts
                    .into_iter()
                    .map(|attempt_id| DirtyWorkspaceEntry {
                        attempt_id,
                        backend: self.backend.as_str().to_owned(),
                        reason: "startup_agent_stop_unconfirmed".to_owned(),
                        recorded_at_utc: ts.clone(),
                    })
                    .collect()
            };
            if let Err(persist_err) = self.persist_dirty_entries_locked(entries) {
                let full_reason = format!(
                    "{base_reason}; failed to persist {DIRTY_WORKSPACES_FILE}: {persist_err}"
                );
                self.set_degraded(full_reason.clone());
                return Err(WorkspaceError::Degraded {
                    reason: full_reason,
                });
            }
            return Err(WorkspaceError::Degraded {
                reason: base_reason,
            });
        }

        let mut removed_attempts = Vec::new();
        for name in list_dir_entry_names(&self.attempts_root())? {
            let target = self.attempts_root().join(&name);
            if let Err(err) = remove_path_any(&target) {
                let mut reason = format!("failed to remove orphan attempt '{name}': {err}");
                self.set_degraded(reason.clone());
                if let Err(persist_err) =
                    self.persist_dirty_entries_locked(vec![DirtyWorkspaceEntry {
                        attempt_id: name,
                        backend: self.backend.as_str().to_owned(),
                        reason: reason.clone(),
                        recorded_at_utc: now_utc_rfc3339(),
                    }])
                {
                    reason = format!(
                        "{reason}; failed to persist {DIRTY_WORKSPACES_FILE}: {persist_err}"
                    );
                    self.set_degraded(reason.clone());
                }
                return Err(WorkspaceError::Degraded { reason });
            }
            removed_attempts.push(name);
        }

        let mut removed_auth_entries = Vec::new();
        for name in list_dir_entry_names(&self.auth_root())? {
            if is_reserved_auth_control_file(&name) {
                continue;
            }
            let target = self.auth_root().join(&name);
            if let Err(err) = remove_path_any(&target) {
                let mut reason = format!("failed to remove orphan auth entry '{name}': {err}");
                self.set_degraded(reason.clone());
                if let Err(persist_err) =
                    self.persist_dirty_entries_locked(vec![DirtyWorkspaceEntry {
                        attempt_id: name,
                        backend: self.backend.as_str().to_owned(),
                        reason: reason.clone(),
                        recorded_at_utc: now_utc_rfc3339(),
                    }])
                {
                    reason = format!(
                        "{reason}; failed to persist {DIRTY_WORKSPACES_FILE}: {persist_err}"
                    );
                    self.set_degraded(reason.clone());
                }
                return Err(WorkspaceError::Degraded { reason });
            }
            removed_auth_entries.push(name);
        }

        Ok(OrphanCleanupReport {
            removed_attempts,
            removed_auth_entries,
        })
    }

    /// Allocates isolated directories for `attempt_id`:
    /// - shared `<work_root>/attempts/<attempt_id>/src`
    /// - private `<work_root>/auth/<attempt_id>` (mode `0o700`)
    /// - valid single-layer `<attempt_iso>` (`^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`)
    ///
    /// Fails closed if the manager is `Degraded`, if `attempt_id` escapes or is invalid, if any
    /// intermediate/target path is a symlink, or if `SpaceProbe` reports fewer than
    /// `min_free_space_bytes`.
    pub fn prepare_attempt(&self, attempt_id: &str) -> Result<AttemptWorkspace, WorkspaceError> {
        if let Some(reason) = self.degraded_reason() {
            return Err(WorkspaceError::Degraded { reason });
        }
        validate_attempt_id(attempt_id)?;
        let attempt_iso = derive_attempt_iso(attempt_id)?;

        self.ensure_base_dirs()?;
        let _ = self.enforce_cache_budget()?;

        let available_bytes = self.space_probe.available_bytes(&self.attempts_root())?;
        if available_bytes < self.min_free_space_bytes {
            return Err(WorkspaceError::InsufficientSpace {
                path: self.attempts_root(),
                available_bytes,
                required_bytes: self.min_free_space_bytes,
            });
        }

        let attempt_dir = resolve_strict_child(&self.attempts_root(), attempt_id)?;
        let src_dir = attempt_dir.join(ATTEMPT_SRC_DIR_NAME);
        if src_dir.symlink_metadata().is_ok() {
            reject_if_symlink(&src_dir)?;
        }
        let auth_dir = resolve_strict_child(&self.auth_root(), attempt_id)?;

        fs::create_dir_all(&src_dir).map_err(|source| WorkspaceError::Io {
            context: format!("create attempt src dir {}", src_dir.display()),
            source,
        })?;
        reject_if_symlink(&attempt_dir)?;
        reject_if_symlink(&src_dir)?;
        verify_canonical_containment(&self.attempts_root(), &src_dir)?;

        ensure_private_dir(&auth_dir)?;
        verify_canonical_containment(&self.auth_root(), &auth_dir)?;

        Ok(AttemptWorkspace {
            attempt_id: attempt_id.to_owned(),
            attempt_iso,
            attempt_dir,
            src_dir,
            auth_dir,
        })
    }

    /// Cleans up `<work_root>/attempts/<attempt_id>` and `<work_root>/auth/<attempt_id>` ONLY when
    /// `agent_stop_and_clean_confirmed == true`.
    ///
    /// If `agent_stop_and_clean_confirmed == false` (representing `UnconfirmedStop` or
    /// `CleanupFailedDegraded`), preserves the shared attempt directory, transitions to `Degraded`
    /// immediately (fail-closed even if marker persistence fails), and atomically persists
    /// `.worker_dirty_workspaces.json`.
    pub fn cleanup_attempt(
        &self,
        attempt_id: &str,
        agent_stop_and_clean_confirmed: bool,
    ) -> Result<(), WorkspaceError> {
        self.cleanup_attempt_with_reason(
            attempt_id,
            agent_stop_and_clean_confirmed,
            "agent_stop_or_cleanup_unconfirmed",
        )
    }

    /// Executor-aware cleanup entry point used by [`crate::coordinator::ExecutorTaskRunner`].
    ///
    /// Deletes `<work_root>/attempts/<attempt_id>` and `<work_root>/auth/<attempt_id>` ONLY when
    /// `agent_stop_and_clean_confirmed == true`. When `false`, preserves the shared workspace,
    /// records `.worker_dirty_workspaces.json` with the supplied reason, and degrades the manager.
    pub fn cleanup_attempt_for_executor(
        &self,
        attempt_id: &str,
        agent_stop_and_clean_confirmed: bool,
        reason: Option<&str>,
    ) -> Result<(), WorkspaceError> {
        self.cleanup_attempt_with_reason(
            attempt_id,
            agent_stop_and_clean_confirmed,
            reason.unwrap_or("agent_stop_or_cleanup_unconfirmed"),
        )
    }

    pub fn cleanup_attempt_with_reason(
        &self,
        attempt_id: &str,
        agent_stop_and_clean_confirmed: bool,
        unconfirmed_reason: &str,
    ) -> Result<(), WorkspaceError> {
        if !agent_stop_and_clean_confirmed {
            let reason = if unconfirmed_reason.trim().is_empty() {
                "agent_stop_or_cleanup_unconfirmed".to_owned()
            } else {
                unconfirmed_reason.to_owned()
            };
            // Mark Degraded BEFORE any validation/IO so even a corrupt existing marker or write
            // error can never fail open.
            let base_degraded = format!(
                "preserved attempt '{attempt_id}' because buck2-agent stop/clean unconfirmed ({reason})"
            );
            self.set_degraded(base_degraded.clone());

            validate_attempt_id(attempt_id)?;
            self.ensure_base_dirs()?;
            let _recovery_lock = FileLockGuard::acquire_blocking(&self.recovery_lock_path())?;

            if let Err(persist_err) = self.persist_dirty_entries_locked(vec![DirtyWorkspaceEntry {
                attempt_id: attempt_id.to_owned(),
                backend: self.backend.as_str().to_owned(),
                reason,
                recorded_at_utc: now_utc_rfc3339(),
            }]) {
                let full_reason = format!(
                    "{base_degraded}; failed to persist {DIRTY_WORKSPACES_FILE}: {persist_err}"
                );
                self.set_degraded(full_reason.clone());
                return Err(WorkspaceError::Degraded {
                    reason: full_reason,
                });
            }
            return Err(WorkspaceError::Degraded {
                reason: base_degraded,
            });
        }

        validate_attempt_id(attempt_id)?;
        if let Err(err) = self.ensure_base_dirs() {
            let reason =
                format!("confirmed cleanup for '{attempt_id}' failed base dir check: {err}");
            self.set_degraded(reason.clone());
            return Err(WorkspaceError::Degraded { reason });
        }
        let _recovery_lock = match FileLockGuard::acquire_blocking(&self.recovery_lock_path()) {
            Ok(guard) => guard,
            Err(err) => {
                let reason =
                    format!("confirmed cleanup for '{attempt_id}' failed recovery lock: {err}");
                self.set_degraded(reason.clone());
                return Err(WorkspaceError::Degraded { reason });
            }
        };

        let fail_degraded = |base_reason: String| -> WorkspaceError {
            self.set_degraded(base_reason.clone());
            let final_reason = match self.persist_dirty_entries_locked(vec![DirtyWorkspaceEntry {
                attempt_id: attempt_id.to_owned(),
                backend: self.backend.as_str().to_owned(),
                reason: base_reason.clone(),
                recorded_at_utc: now_utc_rfc3339(),
            }]) {
                Ok(()) => base_reason,
                Err(persist_err) => {
                    let combined = format!(
                        "{base_reason}; failed to persist {DIRTY_WORKSPACES_FILE}: {persist_err}"
                    );
                    self.set_degraded(combined.clone());
                    combined
                }
            };
            WorkspaceError::Degraded {
                reason: final_reason,
            }
        };

        let attempt_dir = match resolve_strict_child(&self.attempts_root(), attempt_id) {
            Ok(dir) => dir,
            Err(err) => {
                return Err(fail_degraded(format!(
                    "failed to resolve attempt dir '{attempt_id}': {err}"
                )));
            }
        };
        let auth_dir = match resolve_strict_child(&self.auth_root(), attempt_id) {
            Ok(dir) => dir,
            Err(err) => {
                return Err(fail_degraded(format!(
                    "failed to resolve attempt auth dir '{attempt_id}': {err}"
                )));
            }
        };

        if attempt_dir.exists()
            && let Err(err) = remove_path_any(&attempt_dir)
        {
            return Err(fail_degraded(format!(
                "failed to remove attempt dir '{attempt_id}': {err}"
            )));
        }

        if auth_dir.exists()
            && let Err(err) = remove_path_any(&auth_dir)
        {
            return Err(fail_degraded(format!(
                "failed to remove attempt auth dir '{attempt_id}': {err}"
            )));
        }

        Ok(())
    }

    /// Cross-process offline recovery gate for clearing `.worker_dirty_workspaces.json`.
    ///
    /// Lock order strictly adheres to:
    /// 1. `.worker_instance.lock` (`LOCK_EX | LOCK_NB` — fails closed with `EWOULDBLOCK` if a
    ///    resident worker is online!)
    /// 2. `.worker_recovery.lock` (`LOCK_EX`)
    ///
    /// Verifies ALL preconditions before removing `.worker_dirty_workspaces.json`:
    /// - `agent_reconcile_clean == true`
    /// - `scorpio_clean == true`
    /// - `.worker_dirty_workspaces.json` exists, parses cleanly, and passes full validation
    /// - `<work_root>/attempts` contains zero remaining entries
    pub fn verify_and_clear_dirty_state(
        &self,
        agent_reconcile_clean: bool,
        scorpio_clean: bool,
    ) -> Result<(), WorkspaceError> {
        ensure_private_dir(&self.auth_root())?;
        // 1. Refuse to run concurrently with a live resident worker.
        let _instance_lock = FileLockGuard::try_acquire_nonblocking(&self.instance_lock_path())?;
        // 2. Serialize against any recovery/cleanup operation.
        let _recovery_lock = FileLockGuard::acquire_blocking(&self.recovery_lock_path())?;

        if !agent_reconcile_clean {
            return Err(WorkspaceError::RecoveryPreconditionFailed {
                reason: "buck2-agent reconcile/clean state is not confirmed clean".to_owned(),
            });
        }
        if !scorpio_clean {
            return Err(WorkspaceError::RecoveryPreconditionFailed {
                reason: "scorpiofs workspace state is not confirmed clean".to_owned(),
            });
        }

        // Require an existing, intact, valid dirty marker before clearing.
        let dirty_path = self.dirty_workspaces_path();
        let Some(_record) = read_dirty_record_from_path(&dirty_path)? else {
            return Err(WorkspaceError::RecoveryPreconditionFailed {
                reason: format!(
                    "dirty workspace marker {} does not exist",
                    dirty_path.display()
                ),
            });
        };

        // Verify shared /attempts directory is completely empty.
        let attempts_root = self.attempts_root();
        if attempts_root.exists() {
            let remaining = list_dir_entry_names(&attempts_root)?;
            if !remaining.is_empty() {
                return Err(WorkspaceError::RecoveryPreconditionFailed {
                    reason: format!(
                        "shared attempts directory is not empty ({} remaining: {})",
                        remaining.len(),
                        remaining.join(", ")
                    ),
                });
            }
        }

        fs::remove_file(&dirty_path).map_err(|source| WorkspaceError::Io {
            context: format!("remove {}", dirty_path.display()),
            source,
        })?;
        sync_dir(&self.auth_root())?;

        self.clear_degraded_in_memory();
        Ok(())
    }

    /// Marks a top-level cache entry as recently used for LRU eviction (updates both in-memory
    /// LRU timestamp for `noatime` filesystems and filesystem `atime`/`mtime` via `utimensat`).
    pub fn touch_cache_entry(&self, entry_name: &str) -> Result<(), WorkspaceError> {
        if entry_name.is_empty()
            || entry_name == "."
            || entry_name == ".."
            || entry_name.contains('/')
            || entry_name.contains('\\')
            || entry_name.contains('\0')
        {
            return Err(WorkspaceError::InvalidPath {
                reason: format!("invalid cache entry name '{entry_name}'"),
            });
        }
        let path = self.cache_root.join(entry_name);
        let meta = fs::symlink_metadata(&path).map_err(|source| WorkspaceError::Io {
            context: format!("stat cache entry {}", path.display()),
            source,
        })?;
        if meta.file_type().is_symlink() {
            return Err(WorkspaceError::InvalidPath {
                reason: format!("symlink not allowed in cache: {}", path.display()),
            });
        }
        let now = SystemTime::now();
        {
            let mut lru = lock_unpoisoned(&self.cache_last_used);
            lru.insert(entry_name.to_owned(), now);
        }
        touch_path_now(&path)?;
        Ok(())
    }

    /// Enforces `max_cache_bytes` on `<cache_root>` by evicting least-recently-used top-level
    /// entries (`max(in_memory_lru, atime, mtime)`) until total cache size is `<= max_cache_bytes`.
    pub fn enforce_cache_budget(&self) -> Result<CacheEvictionReport, WorkspaceError> {
        fs::create_dir_all(&self.cache_root).map_err(|source| WorkspaceError::Io {
            context: format!("create cache root {}", self.cache_root.display()),
            source,
        })?;

        let mut entries = Vec::new();
        let mut total_bytes: u64 = 0;

        let read_dir = fs::read_dir(&self.cache_root).map_err(|source| WorkspaceError::Io {
            context: format!("read cache root {}", self.cache_root.display()),
            source,
        })?;

        let lru_snapshot = lock_unpoisoned(&self.cache_last_used).clone();
        for item in read_dir {
            let entry = item.map_err(|source| WorkspaceError::Io {
                context: format!("iterate cache root {}", self.cache_root.display()),
                source,
            })?;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let meta = fs::symlink_metadata(&path).map_err(|source| WorkspaceError::Io {
                context: format!("stat cache entry {}", path.display()),
                source,
            })?;
            let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
            let atime = meta.accessed().unwrap_or(UNIX_EPOCH);
            let disk_last_used = mtime.max(atime);
            let last_used = lru_snapshot
                .get(&name)
                .copied()
                .map_or(disk_last_used, |recorded| recorded.max(disk_last_used));
            let size = compute_path_bytes(&path)?;
            total_bytes = total_bytes.saturating_add(size);
            entries.push(CacheEntryMeta {
                name,
                path,
                size,
                last_used,
            });
        }

        let bytes_before = total_bytes;
        let mut evicted_entries = Vec::new();

        if total_bytes > self.max_cache_bytes {
            // Least-recently-used first; deterministic name tie-break.
            entries.sort_by(|a, b| {
                a.last_used
                    .cmp(&b.last_used)
                    .then_with(|| a.name.cmp(&b.name))
            });
            for entry in entries {
                if total_bytes <= self.max_cache_bytes {
                    break;
                }
                remove_path_any(&entry.path).map_err(|source| WorkspaceError::Io {
                    context: format!("evict cache entry {}", entry.path.display()),
                    source,
                })?;
                lock_unpoisoned(&self.cache_last_used).remove(&entry.name);
                total_bytes = total_bytes.saturating_sub(entry.size);
                evicted_entries.push(entry.name);
            }
        }

        Ok(CacheEvictionReport {
            bytes_before,
            bytes_after: total_bytes,
            evicted_entries,
        })
    }

    fn ensure_base_dirs(&self) -> Result<(), WorkspaceError> {
        fs::create_dir_all(&self.work_root).map_err(|source| WorkspaceError::Io {
            context: format!("create work_root {}", self.work_root.display()),
            source,
        })?;
        reject_if_symlink(&self.work_root)?;
        let attempts_root = self.attempts_root();
        fs::create_dir_all(&attempts_root).map_err(|source| WorkspaceError::Io {
            context: format!("create attempts_root {}", attempts_root.display()),
            source,
        })?;
        reject_if_symlink(&attempts_root)?;
        ensure_private_dir(&self.auth_root())?;
        reject_if_symlink(&self.auth_root())?;
        fs::create_dir_all(&self.cache_root).map_err(|source| WorkspaceError::Io {
            context: format!("create cache_root {}", self.cache_root.display()),
            source,
        })?;
        reject_if_symlink(&self.cache_root)?;
        Ok(())
    }

    /// Merges `new_entries` into `<work_root>/auth/.worker_dirty_workspaces.json` using
    /// `fsync` + atomic `rename` + parent-dir `fsync`. Must be called while holding
    /// `.worker_recovery.lock`.
    fn persist_dirty_entries_locked(
        &self,
        new_entries: Vec<DirtyWorkspaceEntry>,
    ) -> Result<(), WorkspaceError> {
        let dirty_path = self.dirty_workspaces_path();
        let mut record = match read_dirty_record_from_path(&dirty_path) {
            Ok(Some(existing)) => existing,
            Ok(None) => DirtyWorkspacesRecord {
                schema_version: DIRTY_WORKSPACES_SCHEMA_VERSION,
                entries: Vec::new(),
            },
            Err(err) => {
                // Never overwrite a corrupt dirty marker; preserve forensic evidence and fail closed.
                return Err(err);
            }
        };

        for entry in new_entries {
            if let Some(existing) = record
                .entries
                .iter_mut()
                .find(|e| e.attempt_id == entry.attempt_id)
            {
                *existing = entry;
            } else {
                record.entries.push(entry);
            }
        }
        record
            .validate()
            .map_err(|reason| WorkspaceError::CorruptDirtyState {
                path: dirty_path.clone(),
                reason,
            })?;

        let serialized = serde_json::to_vec_pretty(&record).map_err(|err| {
            WorkspaceError::CorruptDirtyState {
                path: dirty_path.clone(),
                reason: format!("serialize dirty workspaces record failed: {err}"),
            }
        })?;

        write_file_atomic_fsync(&dirty_path, &serialized, 0o600)
    }
}

struct CacheEntryMeta {
    name: String,
    path: PathBuf,
    size: u64,
    last_used: SystemTime,
}

pub fn is_reserved_auth_control_file(name: &str) -> bool {
    RESERVED_AUTH_CONTROL_FILES.contains(&name)
}

/// Validates a single-layer `attempt_id` rejecting path separators, `..`, leading `.`,
/// control/whitespace characters, reserved control names, and excessive length.
pub fn validate_attempt_id(attempt_id: &str) -> Result<(), WorkspaceError> {
    if attempt_id.is_empty() {
        return Err(WorkspaceError::InvalidPath {
            reason: "attempt_id must not be empty".to_owned(),
        });
    }
    if attempt_id.len() > MAX_ATTEMPT_ID_LEN {
        return Err(WorkspaceError::InvalidPath {
            reason: format!(
                "attempt_id length {} exceeds maximum {MAX_ATTEMPT_ID_LEN}",
                attempt_id.len()
            ),
        });
    }
    if attempt_id == "."
        || attempt_id == ".."
        || attempt_id.starts_with('.')
        || attempt_id.contains("..")
        || attempt_id.contains('/')
        || attempt_id.contains('\\')
        || attempt_id.contains('\0')
        || is_reserved_auth_control_file(attempt_id)
    {
        return Err(WorkspaceError::InvalidPath {
            reason: format!("attempt_id '{attempt_id}' contains forbidden path syntax"),
        });
    }
    let mut chars = attempt_id.chars();
    let Some(first) = chars.next() else {
        return Err(WorkspaceError::InvalidPath {
            reason: "attempt_id must not be empty".to_owned(),
        });
    };
    if !first.is_ascii_alphanumeric() {
        return Err(WorkspaceError::InvalidPath {
            reason: format!("attempt_id '{attempt_id}' must start with an ASCII alphanumeric"),
        });
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) {
        return Err(WorkspaceError::InvalidPath {
            reason: format!(
                "attempt_id '{attempt_id}' contains invalid characters (allowed: [A-Za-z0-9._-])"
            ),
        });
    }
    Ok(())
}

/// Validates a single-layer `buck2 --isolation-dir` directory name matching
/// `^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`.
pub fn validate_attempt_iso(iso: &str) -> Result<(), WorkspaceError> {
    if iso.is_empty() || iso.len() > MAX_ATTEMPT_ISO_LEN {
        return Err(WorkspaceError::InvalidPath {
            reason: format!(
                "attempt_iso length {} out of bounds (1..={MAX_ATTEMPT_ISO_LEN})",
                iso.len()
            ),
        });
    }
    if iso.contains('/') || iso.contains('\\') || iso.contains("..") {
        return Err(WorkspaceError::InvalidPath {
            reason: format!("attempt_iso '{iso}' must be a single path segment without '..'"),
        });
    }
    let mut chars = iso.chars();
    let Some(first) = chars.next() else {
        return Err(WorkspaceError::InvalidPath {
            reason: "attempt_iso must not be empty".to_owned(),
        });
    };
    if !first.is_ascii_alphanumeric()
        || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(WorkspaceError::InvalidPath {
            reason: format!(
                "attempt_iso '{iso}' does not match ^[A-Za-z0-9][A-Za-z0-9._-]{{0,63}}$"
            ),
        });
    }
    Ok(())
}

/// Deterministically derives a single-layer valid `<attempt_iso>` (`^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`)
/// from a validated `attempt_id`.
pub fn derive_attempt_iso(attempt_id: &str) -> Result<String, WorkspaceError> {
    validate_attempt_id(attempt_id)?;
    let iso = if attempt_id.len() <= MAX_ATTEMPT_ISO_LEN {
        attempt_id.to_owned()
    } else {
        let digest = hex::encode(Sha256::digest(attempt_id.as_bytes()));
        // 43 prefix + 1 '-' + 20 hex chars = 64 chars total.
        let prefix = &attempt_id[..43];
        format!("{prefix}-{}", &digest[..20])
    };
    validate_attempt_iso(&iso)?;
    Ok(iso)
}

fn validate_root_path(label: &str, path: &Path) -> Result<(), WorkspaceError> {
    if !path.is_absolute() {
        return Err(WorkspaceError::InvalidPath {
            reason: format!("{label} must be an absolute path: {}", path.display()),
        });
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(WorkspaceError::InvalidPath {
                reason: format!("{label} must not contain '..': {}", path.display()),
            });
        }
    }
    Ok(())
}

fn resolve_strict_child(parent: &Path, child_name: &str) -> Result<PathBuf, WorkspaceError> {
    validate_attempt_id(child_name)?;
    let candidate = parent.join(child_name);
    for comp in candidate.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(WorkspaceError::InvalidPath {
                reason: format!("resolved path contains '..': {}", candidate.display()),
            });
        }
    }
    if candidate.parent() != Some(parent) || !candidate.starts_with(parent) {
        return Err(WorkspaceError::InvalidPath {
            reason: format!(
                "resolved path {} escapes parent {}",
                candidate.display(),
                parent.display()
            ),
        });
    }
    if candidate.symlink_metadata().is_ok() {
        reject_if_symlink(&candidate)?;
    }
    Ok(candidate)
}

fn reject_if_symlink(path: &Path) -> Result<(), WorkspaceError> {
    let meta = fs::symlink_metadata(path).map_err(|source| WorkspaceError::Io {
        context: format!("symlink_metadata({})", path.display()),
        source,
    })?;
    if meta.file_type().is_symlink() {
        return Err(WorkspaceError::InvalidPath {
            reason: format!("symlink not allowed at {}", path.display()),
        });
    }
    Ok(())
}

fn verify_canonical_containment(parent: &Path, child: &Path) -> Result<(), WorkspaceError> {
    let canon_parent = fs::canonicalize(parent).map_err(|source| WorkspaceError::Io {
        context: format!("canonicalize {}", parent.display()),
        source,
    })?;
    let canon_child = fs::canonicalize(child).map_err(|source| WorkspaceError::Io {
        context: format!("canonicalize {}", child.display()),
        source,
    })?;
    if !canon_child.starts_with(&canon_parent) {
        return Err(WorkspaceError::InvalidPath {
            reason: format!(
                "canonical path {} escapes {}",
                canon_child.display(),
                canon_parent.display()
            ),
        });
    }
    Ok(())
}

fn ensure_private_dir(dir: &Path) -> Result<(), WorkspaceError> {
    if dir.symlink_metadata().is_ok() {
        reject_if_symlink(dir)?;
    }
    fs::create_dir_all(dir).map_err(|source| WorkspaceError::Io {
        context: format!("create private dir {}", dir.display()),
        source,
    })?;
    reject_if_symlink(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|source| {
        WorkspaceError::Io {
            context: format!("chmod 0700 {}", dir.display()),
            source,
        }
    })?;
    Ok(())
}

fn touch_path_now(path: &Path) -> Result<(), WorkspaceError> {
    let c_path =
        CString::new(path.as_os_str().as_bytes()).map_err(|_| WorkspaceError::InvalidPath {
            reason: format!("path contains interior NUL byte: {}", path.display()),
        })?;
    let times = [
        libc::timespec {
            tv_sec: 0,
            tv_nsec: libc::UTIME_NOW,
        },
        libc::timespec {
            tv_sec: 0,
            tv_nsec: libc::UTIME_NOW,
        },
    ];
    // SAFETY: `c_path` is NUL-terminated and `times` points to 2 valid `timespec` structs;
    // `AT_SYMLINK_NOFOLLOW` prevents following symlinks.
    let rc = unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            c_path.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc != 0 {
        return Err(WorkspaceError::Io {
            context: format!("utimensat({})", path.display()),
            source: io::Error::last_os_error(),
        });
    }
    Ok(())
}

fn read_dirty_record_from_path(
    path: &Path,
) -> Result<Option<DirtyWorkspacesRecord>, WorkspaceError> {
    if path.symlink_metadata().is_ok() {
        reject_if_symlink(path)?;
    }
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(WorkspaceError::CorruptDirtyState {
                path: path.to_path_buf(),
                reason: format!("failed to read marker file: {source}"),
            });
        }
    };
    let record: DirtyWorkspacesRecord =
        serde_json::from_slice(&bytes).map_err(|err| WorkspaceError::CorruptDirtyState {
            path: path.to_path_buf(),
            reason: format!("invalid JSON: {err}"),
        })?;
    record
        .validate()
        .map_err(|reason| WorkspaceError::CorruptDirtyState {
            path: path.to_path_buf(),
            reason,
        })?;
    Ok(Some(record))
}

fn write_file_atomic_fsync(path: &Path, content: &[u8], mode: u32) -> Result<(), WorkspaceError> {
    let parent = path.parent().ok_or_else(|| WorkspaceError::InvalidPath {
        reason: format!("target path has no parent: {}", path.display()),
    })?;
    ensure_private_dir(parent)?;

    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| WorkspaceError::InvalidPath {
            reason: format!("target path has no filename: {}", path.display()),
        })?;
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

    let write_res = (|| -> Result<(), WorkspaceError> {
        let mut tmp_file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(mode)
            .open(&tmp_path)
            .map_err(|source| WorkspaceError::Io {
                context: format!("create temp file {}", tmp_path.display()),
                source,
            })?;
        tmp_file
            .write_all(content)
            .map_err(|source| WorkspaceError::Io {
                context: format!("write temp file {}", tmp_path.display()),
                source,
            })?;
        tmp_file.sync_all().map_err(|source| WorkspaceError::Io {
            context: format!("fsync temp file {}", tmp_path.display()),
            source,
        })?;
        drop(tmp_file);
        fs::rename(&tmp_path, path).map_err(|source| WorkspaceError::Io {
            context: format!("rename {} -> {}", tmp_path.display(), path.display()),
            source,
        })?;
        sync_dir(parent)?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

fn sync_dir(dir: &Path) -> Result<(), WorkspaceError> {
    let handle = File::open(dir).map_err(|source| WorkspaceError::Io {
        context: format!("open dir for fsync {}", dir.display()),
        source,
    })?;
    handle.sync_all().map_err(|source| WorkspaceError::Io {
        context: format!("fsync dir {}", dir.display()),
        source,
    })
}

fn list_dir_entry_names(dir: &Path) -> Result<Vec<String>, WorkspaceError> {
    let mut names = Vec::new();
    let rd = fs::read_dir(dir).map_err(|source| WorkspaceError::Io {
        context: format!("read_dir {}", dir.display()),
        source,
    })?;
    for entry in rd {
        let entry = entry.map_err(|source| WorkspaceError::Io {
            context: format!("read_dir entry in {}", dir.display()),
            source,
        })?;
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

fn remove_path_any(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    if meta.file_type().is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

fn compute_path_bytes(path: &Path) -> Result<u64, WorkspaceError> {
    let meta = fs::symlink_metadata(path).map_err(|source| WorkspaceError::Io {
        context: format!("symlink_metadata({})", path.display()),
        source,
    })?;
    if meta.file_type().is_symlink() {
        return Ok(meta.len());
    }
    if meta.file_type().is_file() {
        return Ok(meta.len());
    }
    if !meta.file_type().is_dir() {
        return Ok(0);
    }
    let mut total: u64 = 0;
    let rd = fs::read_dir(path).map_err(|source| WorkspaceError::Io {
        context: format!("read_dir({})", path.display()),
        source,
    })?;
    for entry in rd {
        let entry = entry.map_err(|source| WorkspaceError::Io {
            context: format!("read_dir entry({})", path.display()),
            source,
        })?;
        total = total.saturating_add(compute_path_bytes(&entry.path())?);
    }
    Ok(total)
}

fn now_utc_rfc3339() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attempt_id_validation_rejects_traversal_and_control_names() {
        for bad in [
            "",
            ".",
            "..",
            "../escape",
            "a/b",
            "a\\b",
            ".hidden",
            ".boot_epoch",
            ".worker_dirty_workspaces.json",
            "att..01",
            "att 01",
            "att\0null",
            "-leading-dash",
        ] {
            assert!(
                validate_attempt_id(bad).is_err(),
                "expected attempt_id '{bad}' to be rejected"
            );
        }
        assert!(validate_attempt_id("att_0196f3a8").is_ok());
        assert!(validate_attempt_id("attempt-1.rc_2").is_ok());
    }

    #[test]
    fn derive_attempt_iso_produces_valid_single_layer_name_for_short_and_long_ids() {
        let short = derive_attempt_iso("att_0196f3a8").expect("short iso");
        assert_eq!(short, "att_0196f3a8");
        assert!(validate_attempt_iso(&short).is_ok());

        let long_id = format!("att_{}", "a".repeat(90));
        let long_iso = derive_attempt_iso(&long_id).expect("long iso");
        assert_eq!(long_iso.len(), MAX_ATTEMPT_ISO_LEN);
        assert!(validate_attempt_iso(&long_iso).is_ok());
        assert_eq!(long_iso, derive_attempt_iso(&long_id).expect("stable"));
    }

    #[test]
    fn dirty_workspaces_record_rejects_corrupt_missing_or_unknown_fields() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(DIRTY_WORKSPACES_FILE);

        for bad_json in [
            "{not-json",
            r#"{"schema_version": 1}"#,
            r#"{"schema_version": 2, "entries": [{"attempt_id": "att_1", "backend": "scorpiofs", "reason": "x", "recorded_at_utc": "2026-11-23T00:00:00Z"}]}"#,
            r#"{"schema_version": 1, "entries": []}"#,
            r#"{"schema_version": 1, "entries": [{"attempt_id": "att_1", "backend": "unknown", "reason": "x", "recorded_at_utc": "2026-11-23T00:00:00Z"}]}"#,
            r#"{"schema_version": 1, "entries": [{"attempt_id": "att_1", "backend": "scorpiofs", "reason": "x", "recorded_at_utc": "2026-11-23T00:00:00Z", "extra": 1}]}"#,
        ] {
            fs::write(&path, bad_json).expect("write bad json");
            let err = read_dirty_record_from_path(&path).expect_err("must reject bad json");
            assert!(
                matches!(err, WorkspaceError::CorruptDirtyState { .. }),
                "expected CorruptDirtyState for {bad_json}, got {err:?}"
            );
        }
    }

    #[test]
    fn statvfs_space_probe_reports_nonzero_space_for_tempdir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let probe = StatvfsSpaceProbe;
        let bytes = probe
            .available_bytes(&dir.path().join("nonexistent-child"))
            .expect("statvfs should fall back to existing ancestor");
        assert!(bytes > 0);
    }
}
