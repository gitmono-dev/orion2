use std::fmt;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use orion_contracts::TaskSourceRef;
use orion_contracts::ids::{
    validate_commit_sha, validate_id, validate_ref_name, validate_repo_path,
};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::watch;
use tokio::time::Instant;
use url::Url;

use crate::workspace::AttemptWorkspace;

pub const DEFAULT_LIBRA_FETCH_TIMEOUT_SECS: u64 = 120;
const MAX_TOKEN_FILE_BYTES: usize = 16 * 1024;
const MAX_SUBPROCESS_OUTPUT_BYTES: usize = 256 * 1024;
const CHILD_REAP_TIMEOUT: Duration = Duration::from_secs(2);
const AUTH_CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_SAFE_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Lightweight, dependency-free cooperative cancellation token backed by `tokio::sync::watch`.
#[derive(Clone, Debug)]
pub struct CancellationToken {
    tx: watch::Sender<bool>,
    rx: watch::Receiver<bool>,
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancellationToken {
    pub fn new() -> Self {
        let (tx, rx) = watch::channel(false);
        Self { tx, rx }
    }

    pub fn cancel(&self) {
        self.tx.send_replace(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.rx.borrow()
    }

    pub async fn cancelled(&self) {
        let mut rx = self.rx.clone();
        if *rx.borrow() {
            return;
        }
        while rx.changed().await.is_ok() {
            if *rx.borrow() {
                return;
            }
        }
    }
}

#[derive(Debug, Error)]
pub enum LibraError {
    #[error("missing_source_ref: libra backend requires task source")]
    MissingSourceRef,
    #[error("commit_not_found: target commit {commit_sha} not found in remote repository")]
    CommitNotFound { commit_sha: String },
    #[error("invalid libra configuration or input: {reason}")]
    InvalidInput { reason: String },
    #[error("libra fetch cancelled")]
    Cancelled,
    #[error("libra fetch timed out after {timeout:?} during {step}")]
    Timeout { step: String, timeout: Duration },
    #[error("libra subprocess '{step}' failed (exit {exit_code:?}): {stderr}")]
    CommandFailed {
        step: String,
        exit_code: Option<i32>,
        stderr: String,
    },
    #[error("libra auth cleanup failed ({cleanup_error}); primary error: {primary_error}")]
    AuthCleanupFailed {
        cleanup_error: String,
        primary_error: String,
    },
    #[error("libra I/O error ({context}): {source}")]
    Io {
        context: String,
        #[source]
        source: io::Error,
    },
}

impl LibraError {
    pub fn error_code(&self) -> Option<&str> {
        match self {
            Self::MissingSourceRef => Some("missing_source_ref"),
            Self::CommitNotFound { .. } => Some("commit_not_found"),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraCheckoutResult {
    pub remote_url: String,
    pub commit_sha: String,
    pub src_dir: PathBuf,
    pub used_full_fetch_fallback: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthDirState {
    Idle,
    SettingUp,
    CleanupRequested,
}

/// Lock-free-across-await coordination state between `prepare_dirs` setup and
/// `AuthDirCleanupGuard`.
///
/// The internal `std::sync::Mutex` is NEVER held across an `.await` point, so cleanup can NEVER
/// time out waiting on a lock held by a descheduled setup task:
/// - Order 1 (cleanup before setup): setup sees `CleanupRequested` atomically and never creates
///   `auth_dir`.
/// - Order 2 (setup finishes before cleanup): setup transitions `SettingUp -> Idle` atomically;
///   cleanup runs afterward and deletes `auth_dir`.
/// - Order 3 (cleanup requested during setup): cleanup atomically sets `CleanupRequested`; when
///   setup finishes `create_dir_all` it atomically observes `CleanupRequested` and self-deletes
///   `auth_dir` (propagating any error), while cleanup also deletes any already-created dir.
struct AuthDirCoord {
    state: std::sync::Mutex<AuthDirState>,
    setup_done_tx: watch::Sender<Option<Result<(), String>>>,
}

impl AuthDirCoord {
    fn new() -> Self {
        let (setup_done_tx, _) = watch::channel(None);
        Self {
            state: std::sync::Mutex::new(AuthDirState::Idle),
            setup_done_tx,
        }
    }

    fn try_begin_setup(&self) -> bool {
        let mut guard = match self.state.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if *guard == AuthDirState::CleanupRequested {
            return false;
        }
        *guard = AuthDirState::SettingUp;
        true
    }

    /// Atomically transitions `SettingUp -> Idle`. Returns `true` if cleanup was requested while
    /// setup was in flight (caller MUST self-delete `auth_dir`).
    fn finish_setup(&self) -> bool {
        let mut guard = match self.state.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let cleanup_requested = *guard == AuthDirState::CleanupRequested;
        if !cleanup_requested {
            *guard = AuthDirState::Idle;
        }
        cleanup_requested
    }

    /// Atomically sets `CleanupRequested`. Returns `true` if setup was in flight.
    fn request_cleanup(&self) -> bool {
        let mut guard = match self.state.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let was_setting_up = *guard == AuthDirState::SettingUp;
        *guard = AuthDirState::CleanupRequested;
        was_setting_up
    }

    fn mark_setup_done(&self, cleanup_res: Result<(), String>) {
        self.setup_done_tx.send_replace(Some(cleanup_res));
    }

    fn subscribe_setup_done(&self) -> watch::Receiver<Option<Result<(), String>>> {
        self.setup_done_tx.subscribe()
    }
}

/// Drop guard guaranteeing `<work_root>/auth/<attempt_id>` is removed even if the checkout future
/// is dropped mid-await (including mid-cleanup), cancelled, or fails early validation. Never
/// follows symlinks and coordinates via `AuthDirCoord` so a delayed or cancelled setup task can
/// NEVER create an uncleaned `auth_dir`.
struct AuthDirCleanupGuard {
    path: PathBuf,
    coord: std::sync::Arc<AuthDirCoord>,
    armed: bool,
}

impl AuthDirCleanupGuard {
    fn new(path: PathBuf, coord: std::sync::Arc<AuthDirCoord>) -> Self {
        Self {
            path,
            coord,
            armed: true,
        }
    }

    async fn cleanup_now_async(&mut self) -> io::Result<()> {
        self.cleanup_now_async_with_timeouts(AUTH_CLEANUP_TIMEOUT * 2, AUTH_CLEANUP_TIMEOUT)
            .await
    }

    async fn cleanup_now_async_with_timeouts(
        &mut self,
        setup_wait_timeout: Duration,
        remove_timeout: Duration,
    ) -> io::Result<()> {
        if !self.armed {
            return Ok(());
        }
        let mut setup_done_rx = self.coord.subscribe_setup_done();
        let was_setting_up = self.coord.request_cleanup();
        let path = self.path.clone();
        // Run cleanup in a spawned task so even if the outer future is dropped mid-cleanup,
        // removal still runs to completion. Step 1 waits for any in-flight `setup_task` (with a
        // budget strictly larger than `setup_task`'s own `AUTH_CLEANUP_TIMEOUT` so setup's own
        // timeout/failure is observed cleanly). Step 2 ALWAYS runs `remove_private_auth_dir_async`
        // under its own dedicated `remove_timeout`, even if Step 1 timed out or reported an error.
        // Only disarm on `Ok(())`.
        let join_res = tokio::spawn(async move {
            let mut setup_cleanup_err: Option<String> = None;
            let mut setup_wait_timed_out = false;
            if was_setting_up {
                match tokio::time::timeout(
                    setup_wait_timeout,
                    setup_done_rx.wait_for(|v| v.is_some()),
                )
                .await
                {
                    Ok(Ok(outcome)) => {
                        if let Some(Err(err_msg)) = outcome.as_ref() {
                            setup_cleanup_err = Some(err_msg.clone());
                        }
                    }
                    Ok(Err(_)) => {
                        setup_cleanup_err = Some(
                            "auth dir setup task exited without reporting cleanup outcome"
                                .to_owned(),
                        );
                    }
                    Err(_) => {
                        setup_wait_timed_out = true;
                    }
                }
            }

            let rm_res =
                match tokio::time::timeout(remove_timeout, remove_private_auth_dir_async(&path))
                    .await
                {
                    Ok(inner) => inner,
                    Err(_) => Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!(
                            "removing private auth dir {} timed out after {:?}",
                            path.display(),
                            remove_timeout
                        ),
                    )),
                };

            match rm_res {
                Err(rm_err) => {
                    if let Some(err_msg) = setup_cleanup_err {
                        Err(io::Error::new(
                            rm_err.kind(),
                            format!("{rm_err}; setup self-delete also failed: {err_msg}"),
                        ))
                    } else if setup_wait_timed_out {
                        Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!(
                                "waiting for auth dir setup task for {} timed out after {:?}; direct removal also failed: {rm_err}",
                                path.display(),
                                setup_wait_timeout
                            ),
                        ))
                    } else {
                        Err(rm_err)
                    }
                }
                Ok(()) => {
                    if let Some(err_msg) = setup_cleanup_err {
                        Err(io::Error::other(format!(
                            "setup self-delete failed: {err_msg}"
                        )))
                    } else if setup_wait_timed_out {
                        Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!(
                                "waiting for auth dir setup task for {} timed out after {:?}",
                                path.display(),
                                setup_wait_timeout
                            ),
                        ))
                    } else {
                        Ok(())
                    }
                }
            }
        })
        .await;

        let res = match join_res {
            Ok(inner) => inner,
            Err(join_err) => Err(io::Error::other(format!(
                "auth dir cleanup task failed: {join_err}"
            ))),
        };
        if res.is_ok() {
            self.armed = false;
        }
        res
    }
}

impl Drop for AuthDirCleanupGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        let mut setup_done_rx = self.coord.subscribe_setup_done();
        let was_setting_up = self.coord.request_cleanup();
        let path = self.path.clone();
        // Never block a Tokio runtime thread in `Drop`: schedule bounded async cleanup on the
        // current runtime when available, keeping setup-wait and direct-removal budgets separate
        // so removal still executes even if setup wait times out.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if was_setting_up {
                    let _ = tokio::time::timeout(
                        AUTH_CLEANUP_TIMEOUT * 2,
                        setup_done_rx.wait_for(|v| v.is_some()),
                    )
                    .await;
                }
                let _ = tokio::time::timeout(
                    AUTH_CLEANUP_TIMEOUT,
                    remove_private_auth_dir_async(&path),
                )
                .await;
            });
        } else {
            let _ = remove_private_auth_dir(&path);
        }
    }
}

/// Drop guard ensuring the entire spawned `libra` process group is killed (`SIGKILL`) if the
/// future is cancelled or dropped mid-await.
struct ProcessGroupKillGuard {
    pgid: Option<i32>,
}

impl ProcessGroupKillGuard {
    fn new(pid: Option<u32>) -> Self {
        let pgid = pid.and_then(|p| i32::try_from(p).ok()).filter(|&g| g > 0);
        Self { pgid }
    }

    fn kill_group(&self) {
        if let Some(pgid) = self.pgid {
            // SAFETY: `pgid` is a positive process group ID created by `Command::process_group(0)`.
            let _ = unsafe { libc::kill(-pgid, libc::SIGKILL) };
        }
    }

    fn disarm(&mut self) {
        self.pgid = None;
    }
}

impl Drop for ProcessGroupKillGuard {
    fn drop(&mut self) {
        self.kill_group();
    }
}

/// Optional `libra` workspace fetcher enabled explicitly via `ORION_WORKER_WORKSPACE_BACKEND=libra`.
pub struct LibraFetcher {
    mega2_base_url: Url,
    username: Option<String>,
    token_file: Option<PathBuf>,
    libra_bin: PathBuf,
    timeout: Duration,
}

impl fmt::Debug for LibraFetcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LibraFetcher")
            .field("mega2_base_url", &self.mega2_base_url.as_str())
            .field("username", &self.username)
            .field(
                "token_file",
                &self.token_file.as_ref().map(|_| "[REDACTED]"),
            )
            .field("libra_bin", &self.libra_bin)
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl LibraFetcher {
    pub fn new(
        mega2_base_url: Url,
        username: Option<String>,
        token_file: Option<PathBuf>,
    ) -> Result<Self, LibraError> {
        validate_base_url(&mega2_base_url)?;
        if let Some(ref user) = username {
            validate_username(user)?;
        }
        if username.is_some() != token_file.is_some() {
            return Err(LibraError::InvalidInput {
                reason: "mega2_username and mega2_token_file must be provided together".to_owned(),
            });
        }
        Ok(Self {
            mega2_base_url,
            username,
            token_file,
            libra_bin: PathBuf::from("libra"),
            timeout: Duration::from_secs(DEFAULT_LIBRA_FETCH_TIMEOUT_SECS),
        })
    }

    pub fn with_libra_bin(mut self, bin: impl Into<PathBuf>) -> Self {
        self.libra_bin = bin.into();
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Result<Self, LibraError> {
        if timeout.is_zero() {
            return Err(LibraError::InvalidInput {
                reason: "libra fetch timeout must be greater than zero".to_owned(),
            });
        }
        self.timeout = timeout;
        Ok(self)
    }

    /// Composes a trusted remote URL solely from `ORION_WORKER_MEGA2_BASE_URL` and a validated
    /// `source.repo_path` (forbidding `@`, `?`, `#`, whitespace, `..`, backslashes, and control
    /// characters).
    pub fn compose_remote_url(&self, source: Option<&TaskSourceRef>) -> Result<Url, LibraError> {
        let Some(source) = source else {
            return Err(LibraError::MissingSourceRef);
        };
        compose_trusted_remote_url(&self.mega2_base_url, &source.repo_path)
    }

    /// Checks out `source.commit_sha` into the shared `workspace.src_dir` using isolated private
    /// auth state in `workspace.auth_dir`, `LIBRA_NO_HOOKS=1`, a cleared allowlisted environment,
    /// stdin `libra auth login --with-token`, two-stage fetch (shallow `--depth 1` ->
    /// `rev-parse --verify` -> full fetch fallback), and `switch --detach` + `HEAD == commit_sha`
    /// verification.
    ///
    /// Enforces a single overall deadline and cooperative cancellation across ALL steps (including
    /// token reading and subprocess output draining) and ALWAYS deletes `workspace.auth_dir`
    /// immediately before returning (including on early errors or dropped futures).
    pub async fn fetch_checkout(
        &self,
        workspace: &AttemptWorkspace,
        source: Option<&TaskSourceRef>,
        cancel: &CancellationToken,
    ) -> Result<LibraCheckoutResult, LibraError> {
        let deadline = Instant::now() + self.timeout;
        let coord = std::sync::Arc::new(AuthDirCoord::new());
        // Arm RAII cleanup guard BEFORE any early return or await so `workspace.auth_dir` is
        // guaranteed removed even on early errors, cancellation, timeout, or future drop.
        let mut auth_cleanup =
            AuthDirCleanupGuard::new(workspace.auth_dir.clone(), std::sync::Arc::clone(&coord));

        let result = self
            .fetch_checkout_inner(workspace, source, cancel, deadline, &coord)
            .await;

        if let Err(cleanup_err) = auth_cleanup.cleanup_now_async().await {
            return match result {
                Ok(_) => Err(LibraError::Io {
                    context: format!("cleanup private auth dir {}", workspace.auth_dir.display()),
                    source: cleanup_err,
                }),
                Err(primary) => Err(LibraError::AuthCleanupFailed {
                    cleanup_error: cleanup_err.to_string(),
                    primary_error: primary.to_string(),
                }),
            };
        }
        result
    }

    async fn fetch_checkout_inner(
        &self,
        workspace: &AttemptWorkspace,
        source: Option<&TaskSourceRef>,
        cancel: &CancellationToken,
        deadline: Instant,
        coord: &std::sync::Arc<AuthDirCoord>,
    ) -> Result<LibraCheckoutResult, LibraError> {
        if cancel.is_cancelled() {
            return Err(LibraError::Cancelled);
        }
        let Some(source) = source else {
            return Err(LibraError::MissingSourceRef);
        };
        let remote_url = compose_trusted_remote_url(&self.mega2_base_url, &source.repo_path)?;
        validate_commit_sha(&source.commit_sha).map_err(|err| LibraError::InvalidInput {
            reason: format!("invalid commit_sha '{}': {err}", source.commit_sha),
        })?;
        let fetch_refspec = match resolve_effective_ref_name(source)? {
            Some(ref_name) => Some(format_fetch_refspec(&ref_name)?),
            None => None,
        };

        // Ensure shared src_dir and private 0700 auth_dir exist (non-symlink) under `coord`
        // and the same overall deadline/cancellation token. `coord`'s mutex is NEVER held across
        // `.await`: if cleanup is requested before or during setup, setup atomically observes
        // `CleanupRequested`, self-deletes `auth_dir`, and notifies `setup_done`.
        let src_dir_owned = workspace.src_dir.clone();
        let auth_dir_owned = workspace.auth_dir.clone();
        let setup_coord = std::sync::Arc::clone(coord);
        let setup_task = tokio::spawn(async move {
            if !setup_coord.try_begin_setup() {
                setup_coord.mark_setup_done(Ok(()));
                return Err(LibraError::Cancelled);
            }
            let src_res = ensure_dir_not_symlink_async(&src_dir_owned, None).await;
            let auth_res = match src_res {
                Ok(()) => ensure_dir_not_symlink_async(&auth_dir_owned, Some(0o700)).await,
                Err(err) => Err(err),
            };
            let cleanup_requested = setup_coord.finish_setup();
            if cleanup_requested {
                let rm_res = tokio::time::timeout(
                    AUTH_CLEANUP_TIMEOUT,
                    remove_private_auth_dir_async(&auth_dir_owned),
                )
                .await;
                let outcome = match rm_res {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(err)) => Err(err.to_string()),
                    Err(_) => Err(format!(
                        "removing auth dir timed out after {:?}",
                        AUTH_CLEANUP_TIMEOUT
                    )),
                };
                setup_coord.mark_setup_done(outcome.clone());
                return match outcome {
                    Ok(()) => Err(LibraError::Cancelled),
                    Err(err_msg) => Err(LibraError::AuthCleanupFailed {
                        cleanup_error: err_msg,
                        primary_error: "cancelled during directory setup".to_owned(),
                    }),
                };
            }
            setup_coord.mark_setup_done(Ok(()));
            auth_res
        });
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(LibraError::Cancelled),
            _ = tokio::time::sleep_until(deadline) => {
                return Err(LibraError::Timeout {
                    step: "prepare_dirs".to_owned(),
                    timeout: self.timeout,
                });
            }
            join_res = setup_task => {
                match join_res {
                    Ok(res) => res?,
                    Err(join_err) => {
                        return Err(LibraError::Io {
                            context: "prepare attempt directories".to_owned(),
                            source: io::Error::other(join_err.to_string()),
                        });
                    }
                }
            }
        };

        // Read token file asynchronously under the same overall deadline and cancellation token.
        let secret_token = match &self.token_file {
            Some(path) => {
                let token = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(LibraError::Cancelled),
                    _ = tokio::time::sleep_until(deadline) => {
                        return Err(LibraError::Timeout {
                            step: "read_token_file".to_owned(),
                            timeout: self.timeout,
                        });
                    }
                    res = read_token_file_async(path) => res?,
                };
                Some(token)
            }
            None => None,
        };

        let auth_env = IsolatedLibraEnv::new(&workspace.auth_dir);

        // 1. Initialize clean repo without vault/GPG setup.
        self.run_libra_cmd(
            "init",
            &workspace.src_dir,
            &auth_env,
            &["init", "--vault", "false"],
            None,
            secret_token.as_deref(),
            deadline,
            cancel,
        )
        .await?;

        // 2. Configure trusted remote URL.
        self.run_libra_cmd(
            "remote_add",
            &workspace.src_dir,
            &auth_env,
            &["remote", "add", "origin", remote_url.as_str()],
            None,
            secret_token.as_deref(),
            deadline,
            cancel,
        )
        .await?;

        // 3. Authenticate via stdin `--with-token` into isolated private `auth_dir` only.
        if let (Some(username), Some(token)) = (&self.username, &secret_token) {
            let host = format_auth_host(&self.mega2_base_url)?;
            let stdin_payload = format!("{token}\n");
            self.run_libra_cmd(
                "auth_login",
                &workspace.src_dir,
                &auth_env,
                &[
                    "auth",
                    "login",
                    "--host",
                    &host,
                    "--username",
                    username,
                    "--with-token",
                ],
                Some(stdin_payload.as_bytes()),
                Some(token.as_str()),
                deadline,
                cancel,
            )
            .await?;
        }

        // 4. Stage 1: shallow fetch (`fetch origin <refspec> --depth 1`), then check for the commit.
        let shallow_ref = fetch_refspec
            .as_deref()
            .unwrap_or(source.commit_sha.as_str());
        let shallow_res = self
            .run_libra_cmd(
                "fetch_shallow",
                &workspace.src_dir,
                &auth_env,
                &["fetch", "origin", shallow_ref, "--depth", "1"],
                None,
                secret_token.as_deref(),
                deadline,
                cancel,
            )
            .await;

        if let Err(err @ (LibraError::Cancelled | LibraError::Timeout { .. })) = shallow_res {
            return Err(err);
        }

        let mut commit_present = if shallow_res.is_ok() {
            self.verify_commit_object(
                &workspace.src_dir,
                &auth_env,
                &source.commit_sha,
                secret_token.as_deref(),
                deadline,
                cancel,
            )
            .await?
        } else {
            false
        };

        // 5. Stage 2 fallback: full fetch when target commit is older than shallow tip.
        let mut used_full_fetch_fallback = false;
        if !commit_present {
            used_full_fetch_fallback = true;
            let full_args: Vec<&str> = match fetch_refspec.as_deref() {
                Some(refspec) => vec!["fetch", "origin", refspec],
                None => vec!["fetch", "origin"],
            };
            let full_res = self
                .run_libra_cmd(
                    "fetch_full",
                    &workspace.src_dir,
                    &auth_env,
                    &full_args,
                    None,
                    secret_token.as_deref(),
                    deadline,
                    cancel,
                )
                .await;
            if let Err(err @ (LibraError::Cancelled | LibraError::Timeout { .. })) = full_res {
                return Err(err);
            }
            if full_res.is_ok() {
                commit_present = self
                    .verify_commit_object(
                        &workspace.src_dir,
                        &auth_env,
                        &source.commit_sha,
                        secret_token.as_deref(),
                        deadline,
                        cancel,
                    )
                    .await?;
            }
            // Real `libra fetch` on a repo that already received the ref tip via `--depth 1`
            // keeps the tip in `have` and does not deepen older commits in place. When `.libra/shallow`
            // is present and the target commit is still missing, re-initialize `.libra` cleanly inside
            // this attempt's private `src_dir` and run an unshallow full fetch without `--depth`.
            if !commit_present {
                let libra_dir = workspace.src_dir.join(".libra");
                let shallow_marker = libra_dir.join("shallow");
                if tokio::fs::symlink_metadata(&shallow_marker)
                    .await
                    .is_ok_and(|m| m.is_file())
                    && tokio::fs::symlink_metadata(&libra_dir)
                        .await
                        .is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
                {
                    tokio::fs::remove_dir_all(&libra_dir)
                        .await
                        .map_err(|source| LibraError::Io {
                            context: format!(
                                "reset shallow .libra dir {} for full fallback",
                                libra_dir.display()
                            ),
                            source,
                        })?;
                    self.run_libra_cmd(
                        "init_full_fallback",
                        &workspace.src_dir,
                        &auth_env,
                        &["init", "--vault", "false"],
                        None,
                        secret_token.as_deref(),
                        deadline,
                        cancel,
                    )
                    .await?;
                    self.run_libra_cmd(
                        "remote_add_full_fallback",
                        &workspace.src_dir,
                        &auth_env,
                        &["remote", "add", "origin", remote_url.as_str()],
                        None,
                        secret_token.as_deref(),
                        deadline,
                        cancel,
                    )
                    .await?;
                    let reinit_res = self
                        .run_libra_cmd(
                            "fetch_full_reinit",
                            &workspace.src_dir,
                            &auth_env,
                            &full_args,
                            None,
                            secret_token.as_deref(),
                            deadline,
                            cancel,
                        )
                        .await;
                    if let Err(err @ (LibraError::Cancelled | LibraError::Timeout { .. })) =
                        reinit_res
                    {
                        return Err(err);
                    }
                    if reinit_res.is_ok() {
                        commit_present = self
                            .verify_commit_object(
                                &workspace.src_dir,
                                &auth_env,
                                &source.commit_sha,
                                secret_token.as_deref(),
                                deadline,
                                cancel,
                            )
                            .await?;
                    }
                }
            }
            if !commit_present && fetch_refspec.is_some() {
                let all_res = self
                    .run_libra_cmd(
                        "fetch_full_origin",
                        &workspace.src_dir,
                        &auth_env,
                        &["fetch", "origin"],
                        None,
                        secret_token.as_deref(),
                        deadline,
                        cancel,
                    )
                    .await;
                if let Err(err @ (LibraError::Cancelled | LibraError::Timeout { .. })) = all_res {
                    return Err(err);
                }
                if all_res.is_ok() {
                    commit_present = self
                        .verify_commit_object(
                            &workspace.src_dir,
                            &auth_env,
                            &source.commit_sha,
                            secret_token.as_deref(),
                            deadline,
                            cancel,
                        )
                        .await?;
                }
            }
        }

        if !commit_present {
            return Err(LibraError::CommitNotFound {
                commit_sha: source.commit_sha.clone(),
            });
        }

        // 6. Detach checkout at exact `commit_sha` and verify `HEAD == commit_sha`.
        self.run_libra_cmd(
            "switch_detach",
            &workspace.src_dir,
            &auth_env,
            &["switch", "--detach", &source.commit_sha],
            None,
            secret_token.as_deref(),
            deadline,
            cancel,
        )
        .await?;

        let head_out = self
            .run_libra_cmd(
                "verify_head",
                &workspace.src_dir,
                &auth_env,
                &["rev-parse", "--verify", "HEAD"],
                None,
                secret_token.as_deref(),
                deadline,
                cancel,
            )
            .await?;
        let head_sha = head_out.trim();
        if head_sha != source.commit_sha {
            return Err(LibraError::CommitNotFound {
                commit_sha: source.commit_sha.clone(),
            });
        }

        Ok(LibraCheckoutResult {
            remote_url: remote_url.into(),
            commit_sha: source.commit_sha.clone(),
            src_dir: workspace.src_dir.clone(),
            used_full_fetch_fallback,
        })
    }

    /// Whether `commit_sha` is present in the attempt's repository.
    ///
    /// The `^{commit}` is essential: like Git, `rev-parse --verify` accepts a bare full-length
    /// ID without checking that the object exists.
    async fn verify_commit_object(
        &self,
        src_dir: &Path,
        auth_env: &IsolatedLibraEnv,
        commit_sha: &str,
        secret: Option<&str>,
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> Result<bool, LibraError> {
        match self
            .run_libra_cmd(
                "rev_parse_verify",
                src_dir,
                auth_env,
                &["rev-parse", "--verify", &format!("{commit_sha}^{{commit}}")],
                None,
                secret,
                deadline,
                cancel,
            )
            .await
        {
            Ok(stdout) => Ok(stdout.trim() == commit_sha),
            Err(err @ (LibraError::Cancelled | LibraError::Timeout { .. })) => Err(err),
            Err(LibraError::CommandFailed { .. }) => Ok(false),
            Err(other) => Err(other),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_libra_cmd(
        &self,
        step: &str,
        cwd: &Path,
        auth_env: &IsolatedLibraEnv,
        args: &[&str],
        stdin_bytes: Option<&[u8]>,
        secret_to_redact: Option<&str>,
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> Result<String, LibraError> {
        if cancel.is_cancelled() {
            return Err(LibraError::Cancelled);
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(LibraError::Timeout {
                step: step.to_owned(),
                timeout: self.timeout,
            });
        };
        if remaining.is_zero() {
            return Err(LibraError::Timeout {
                step: step.to_owned(),
                timeout: self.timeout,
            });
        }

        // Scrub the ENTIRE inherited environment and provide strictly a minimal allowlist so no
        // ambient credentials (AWS/Git/Mega/Orion/SSH tokens) can leak into `libra` or descendants.
        let mut cmd = Command::new(&self.libra_bin);
        cmd.args(args)
            .current_dir(cwd)
            .env_clear()
            .env(
                "PATH",
                std::env::var_os("PATH").unwrap_or_else(|| DEFAULT_SAFE_PATH.into()),
            )
            .env("LIBRA_NO_HOOKS", "1")
            .env("HOME", &auth_env.home)
            .env("XDG_CONFIG_HOME", &auth_env.xdg_config_home)
            .env("LIBRA_CONFIG_GLOBAL_DB", &auth_env.global_db)
            .stdin(if stdin_bytes.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for key in ["LANG", "LC_ALL", "TZ", "SSL_CERT_FILE", "SSL_CERT_DIR"] {
            if let Some(val) = std::env::var_os(key) {
                cmd.env(key, val);
            }
        }
        // Isolate into its own process group so timeout/cancellation/drop kills all descendants.
        cmd.process_group(0);

        let mut child = cmd.spawn().map_err(|source| LibraError::Io {
            context: format!("spawn {} ({step})", self.libra_bin.display()),
            source,
        })?;
        let mut pg_guard = ProcessGroupKillGuard::new(child.id());

        if let Some(input) = stdin_bytes
            && let Some(mut stdin) = child.stdin.take()
        {
            let write_fut = async {
                stdin.write_all(input).await?;
                stdin.shutdown().await
            };
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    terminate_child_group(&mut child, &mut pg_guard).await;
                    return Err(LibraError::Cancelled);
                }
                _ = tokio::time::sleep_until(deadline) => {
                    terminate_child_group(&mut child, &mut pg_guard).await;
                    return Err(LibraError::Timeout {
                        step: step.to_owned(),
                        timeout: self.timeout,
                    });
                }
                res = write_fut => {
                    if let Err(err) = res
                        && err.kind() != io::ErrorKind::BrokenPipe
                    {
                        terminate_child_group(&mut child, &mut pg_guard).await;
                        return Err(LibraError::Io {
                            context: format!("write stdin for libra {step}"),
                            source: err,
                        });
                    }
                }
            }
        }

        let mut stdout_task = child
            .stdout
            .take()
            .map(|pipe| tokio::spawn(read_bounded(pipe, MAX_SUBPROCESS_OUTPUT_BYTES)));
        let mut stderr_task = child
            .stderr
            .take()
            .map(|pipe| tokio::spawn(read_bounded(pipe, MAX_SUBPROCESS_OUTPUT_BYTES)));

        let status = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                terminate_child_group(&mut child, &mut pg_guard).await;
                abort_output_tasks(&mut stdout_task, &mut stderr_task);
                return Err(LibraError::Cancelled);
            }
            _ = tokio::time::sleep_until(deadline) => {
                terminate_child_group(&mut child, &mut pg_guard).await;
                abort_output_tasks(&mut stdout_task, &mut stderr_task);
                return Err(LibraError::Timeout {
                    step: step.to_owned(),
                    timeout: self.timeout,
                });
            }
            wait_res = child.wait() => {
                wait_res.map_err(|source| LibraError::Io {
                    context: format!("wait libra {step}"),
                    source,
                })?
            }
        };

        // Drain stdout/stderr under the SAME deadline and cancellation token so a rogue descendant
        // keeping pipes open after the leader exits cannot stall the worker indefinitely!
        let collect_fut = async {
            let stdout_bytes = match stdout_task.take() {
                Some(t) => t.await.ok().and_then(Result::ok).unwrap_or_default(),
                None => Vec::new(),
            };
            let stderr_bytes = match stderr_task.take() {
                Some(t) => t.await.ok().and_then(Result::ok).unwrap_or_default(),
                None => Vec::new(),
            };
            (stdout_bytes, stderr_bytes)
        };

        let (stdout_bytes, stderr_bytes) = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                pg_guard.kill_group();
                pg_guard.disarm();
                return Err(LibraError::Cancelled);
            }
            _ = tokio::time::sleep_until(deadline) => {
                pg_guard.kill_group();
                pg_guard.disarm();
                return Err(LibraError::Timeout {
                    step: format!("{step}_output_drain"),
                    timeout: self.timeout,
                });
            }
            outputs = collect_fut => {
                // Always kill any stray detached descendants in the child's process group (e.g.
                // background helpers that closed stdio and outlived the leader) before disarming.
                pg_guard.kill_group();
                pg_guard.disarm();
                outputs
            }
        };

        let stdout_str = redact_secret(&String::from_utf8_lossy(&stdout_bytes), secret_to_redact);
        let stderr_str = redact_secret(&String::from_utf8_lossy(&stderr_bytes), secret_to_redact);

        if !status.success() {
            return Err(LibraError::CommandFailed {
                step: step.to_owned(),
                exit_code: status.code(),
                stderr: stderr_str.trim().to_owned(),
            });
        }

        Ok(stdout_str)
    }
}

struct IsolatedLibraEnv {
    home: PathBuf,
    xdg_config_home: PathBuf,
    global_db: PathBuf,
}

impl IsolatedLibraEnv {
    fn new(auth_dir: &Path) -> Self {
        Self {
            home: auth_dir.to_path_buf(),
            xdg_config_home: auth_dir.join("xdg_config"),
            global_db: auth_dir.join("libra_global.db"),
        }
    }
}

/// Resolves the effective remote ref name from `TaskSourceRef`:
/// - Validates `source.cl_link` via `validate_id` whenever present.
/// - Uses explicit `source.ref_name` when present (validated via `validate_ref_name`).
/// - Otherwise, when `source.cl_link` is present, safely derives `refs/cl/<cl_link>` and
///   validates it via `validate_ref_name`.
pub fn resolve_effective_ref_name(source: &TaskSourceRef) -> Result<Option<String>, LibraError> {
    if let Some(ref cl_link) = source.cl_link {
        validate_id("cl_link", cl_link).map_err(|err| LibraError::InvalidInput {
            reason: format!("invalid cl_link '{cl_link}': {err}"),
        })?;
    }
    if let Some(ref ref_name) = source.ref_name {
        validate_ref_name(ref_name).map_err(|err| LibraError::InvalidInput {
            reason: format!("invalid ref_name '{ref_name}': {err}"),
        })?;
        if ref_name.starts_with('-') {
            return Err(LibraError::InvalidInput {
                reason: format!("ref_name must not start with '-': {ref_name}"),
            });
        }
        return Ok(Some(ref_name.clone()));
    }
    if let Some(ref cl_link) = source.cl_link {
        let derived = format!("refs/cl/{cl_link}");
        validate_ref_name(&derived).map_err(|err| LibraError::InvalidInput {
            reason: format!("invalid derived CL ref_name '{derived}': {err}"),
        })?;
        return Ok(Some(derived));
    }
    Ok(None)
}

/// Formats a validated ref name into a `libra fetch` refspec argument.
///
/// Real `libra fetch` only permits implicit destinations for short branch names, `refs/heads/*`,
/// and `refs/mr/*` (rejecting bare `refs/cl/*` with `LBR-CLI-002`). For any other `refs/*`
/// namespace (notably `refs/cl/<link>`), returns `+<ref>:refs/remotes/origin/<suffix>`.
pub fn format_fetch_refspec(ref_name: &str) -> Result<String, LibraError> {
    validate_ref_name(ref_name).map_err(|err| LibraError::InvalidInput {
        reason: format!("invalid ref_name '{ref_name}': {err}"),
    })?;
    if ref_name.contains(':') || ref_name.contains('*') {
        return Err(LibraError::InvalidInput {
            reason: format!("ref_name must not contain ':' or '*': {ref_name}"),
        });
    }
    if !ref_name.starts_with("refs/")
        || ref_name.starts_with("refs/heads/")
        || ref_name.starts_with("refs/mr/")
    {
        return Ok(ref_name.to_owned());
    }
    let suffix = &ref_name["refs/".len()..];
    if suffix.is_empty()
        || suffix == "HEAD"
        || suffix.ends_with("/HEAD")
        || suffix.starts_with('/')
        || suffix.ends_with('/')
        || suffix.contains("//")
    {
        return Err(LibraError::InvalidInput {
            reason: format!("invalid custom ref_name for fetch refspec: '{ref_name}'"),
        });
    }
    Ok(format!("+{ref_name}:refs/remotes/origin/{suffix}"))
}

/// Validates and composes a trusted remote URL from `ORION_WORKER_MEGA2_BASE_URL` and
/// `source.repo_path`.
pub fn compose_trusted_remote_url(base_url: &Url, repo_path: &str) -> Result<Url, LibraError> {
    validate_base_url(base_url)?;
    validate_repo_path_strict(repo_path)?;

    let mut composed = base_url.clone();
    let base_path = composed.path().trim_end_matches('/');
    let full_path = if base_path.is_empty() {
        repo_path.to_owned()
    } else {
        format!("{base_path}{repo_path}")
    };
    composed.set_path(&full_path);

    // Defense-in-depth: confirm origin, no credentials, no query/fragment.
    if composed.scheme() != base_url.scheme()
        || composed.host_str() != base_url.host_str()
        || composed.port_or_known_default() != base_url.port_or_known_default()
        || !composed.username().is_empty()
        || composed.password().is_some()
        || composed.query().is_some()
        || composed.fragment().is_some()
    {
        return Err(LibraError::InvalidInput {
            reason: format!(
                "composed remote URL mutated trusted origin for repo_path '{repo_path}'"
            ),
        });
    }
    Ok(composed)
}

pub fn validate_repo_path_strict(repo_path: &str) -> Result<(), LibraError> {
    if repo_path.is_empty()
        || repo_path.contains('@')
        || repo_path.contains('?')
        || repo_path.contains('#')
        || repo_path.contains("..")
        || repo_path.contains('\\')
        || repo_path.contains('\0')
        || repo_path.chars().any(char::is_whitespace)
    {
        return Err(LibraError::InvalidInput {
            reason: format!(
                "repo_path '{repo_path}' contains forbidden characters (@/?/#/whitespace/..)"
            ),
        });
    }
    validate_repo_path(repo_path).map_err(|err| LibraError::InvalidInput {
        reason: format!("invalid repo_path '{repo_path}': {err}"),
    })
}

fn validate_base_url(base_url: &Url) -> Result<(), LibraError> {
    if base_url.scheme() != "http" && base_url.scheme() != "https" {
        return Err(LibraError::InvalidInput {
            reason: format!("mega2_base_url must use http or https: {base_url}"),
        });
    }
    if base_url.host_str().is_none() {
        return Err(LibraError::InvalidInput {
            reason: format!("mega2_base_url missing host: {base_url}"),
        });
    }
    if !base_url.username().is_empty() || base_url.password().is_some() {
        return Err(LibraError::InvalidInput {
            reason: "mega2_base_url must not embed credentials".to_owned(),
        });
    }
    if base_url.query().is_some() || base_url.fragment().is_some() {
        return Err(LibraError::InvalidInput {
            reason: "mega2_base_url must not contain query or fragment".to_owned(),
        });
    }
    Ok(())
}

fn validate_username(username: &str) -> Result<(), LibraError> {
    if username.is_empty()
        || username.len() > 128
        || username.starts_with('-')
        || username
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(LibraError::InvalidInput {
            reason: "invalid mega2_username".to_owned(),
        });
    }
    Ok(())
}

fn format_auth_host(base_url: &Url) -> Result<String, LibraError> {
    let host = base_url
        .host_str()
        .ok_or_else(|| LibraError::InvalidInput {
            reason: "mega2_base_url missing host".to_owned(),
        })?;
    Ok(match base_url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    })
}

async fn read_token_file_async(path: &Path) -> Result<String, LibraError> {
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|source| LibraError::Io {
            context: "open mega2 token file".to_owned(),
            source,
        })?;
    let meta = file.metadata().await.map_err(|source| LibraError::Io {
        context: "stat mega2 token file".to_owned(),
        source,
    })?;
    if !meta.is_file() {
        return Err(LibraError::InvalidInput {
            reason: "mega2 token file must be a regular file".to_owned(),
        });
    }
    if meta.len() > MAX_TOKEN_FILE_BYTES as u64 {
        return Err(LibraError::InvalidInput {
            reason: format!("mega2 token file exceeds {MAX_TOKEN_FILE_BYTES} bytes"),
        });
    }
    // Strictly never read more than `MAX_TOKEN_FILE_BYTES` bytes.
    let mut buf = Vec::new();
    let mut limited = file.take(MAX_TOKEN_FILE_BYTES as u64);
    limited
        .read_to_end(&mut buf)
        .await
        .map_err(|source| LibraError::Io {
            context: "read mega2 token file".to_owned(),
            source,
        })?;
    if buf.len() == MAX_TOKEN_FILE_BYTES {
        // Reject exact-cap files so a growing file cannot silently truncate past 16 KiB.
        return Err(LibraError::InvalidInput {
            reason: format!(
                "mega2 token file must be strictly smaller than {MAX_TOKEN_FILE_BYTES} bytes"
            ),
        });
    }
    let raw = String::from_utf8(buf).map_err(|_| LibraError::InvalidInput {
        reason: "mega2 token file is not valid UTF-8".to_owned(),
    })?;
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains('\n')
        || trimmed.contains('\r')
        || trimmed.contains('\0')
    {
        return Err(LibraError::InvalidInput {
            reason: "mega2 token file must contain a single non-empty token line".to_owned(),
        });
    }
    Ok(trimmed.to_owned())
}

async fn ensure_dir_not_symlink_async(dir: &Path, mode: Option<u32>) -> Result<(), LibraError> {
    if let Ok(meta) = tokio::fs::symlink_metadata(dir).await
        && meta.file_type().is_symlink()
    {
        return Err(LibraError::InvalidInput {
            reason: format!("symlink directory not allowed: {}", dir.display()),
        });
    }
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|source| LibraError::Io {
            context: format!("create dir {}", dir.display()),
            source,
        })?;
    let meta = tokio::fs::symlink_metadata(dir)
        .await
        .map_err(|source| LibraError::Io {
            context: format!("stat dir {}", dir.display()),
            source,
        })?;
    if meta.file_type().is_symlink() {
        return Err(LibraError::InvalidInput {
            reason: format!("symlink directory not allowed: {}", dir.display()),
        });
    }
    if let Some(m) = mode {
        tokio::fs::set_permissions(dir, fs::Permissions::from_mode(m))
            .await
            .map_err(|source| LibraError::Io {
                context: format!("chmod {:o} {}", m, dir.display()),
                source,
            })?;
    }
    Ok(())
}

async fn remove_private_auth_dir_async(auth_dir: &Path) -> io::Result<()> {
    match tokio::fs::symlink_metadata(auth_dir).await {
        Ok(meta) if meta.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "refusing to delete symlinked auth_dir {}",
                auth_dir.display()
            ),
        )),
        Ok(meta) if meta.file_type().is_dir() => tokio::fs::remove_dir_all(auth_dir).await,
        Ok(_) => tokio::fs::remove_file(auth_dir).await,
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn remove_private_auth_dir(auth_dir: &Path) -> io::Result<()> {
    match fs::symlink_metadata(auth_dir) {
        Ok(meta) if meta.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "refusing to delete symlinked auth_dir {}",
                auth_dir.display()
            ),
        )),
        Ok(meta) if meta.file_type().is_dir() => fs::remove_dir_all(auth_dir),
        Ok(_) => fs::remove_file(auth_dir),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

async fn read_bounded<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    limit: usize,
) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = reader.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        let remaining = limit.saturating_sub(out.len());
        if remaining > 0 {
            let take = n.min(remaining);
            out.extend_from_slice(&chunk[..take]);
        }
    }
    Ok(out)
}

fn abort_output_tasks(
    stdout_task: &mut Option<tokio::task::JoinHandle<io::Result<Vec<u8>>>>,
    stderr_task: &mut Option<tokio::task::JoinHandle<io::Result<Vec<u8>>>>,
) {
    if let Some(t) = stdout_task.take() {
        t.abort();
    }
    if let Some(t) = stderr_task.take() {
        t.abort();
    }
}

async fn terminate_child_group(
    child: &mut tokio::process::Child,
    pg_guard: &mut ProcessGroupKillGuard,
) {
    pg_guard.kill_group();
    let _ = tokio::time::timeout(CHILD_REAP_TIMEOUT, child.kill()).await;
    let _ = tokio::time::timeout(CHILD_REAP_TIMEOUT, child.wait()).await;
    pg_guard.disarm();
}

fn redact_secret(text: &str, secret: Option<&str>) -> String {
    match secret {
        Some(tok) if !tok.is_empty() => text.replace(tok, "[REDACTED]"),
        _ => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_effective_ref_name_and_format_fetch_refspec_handle_cl_refs() {
        let base_source = |cl_link: Option<&str>, ref_name: Option<&str>| TaskSourceRef {
            repo_path: "/project/orion2".to_owned(),
            commit_sha: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
            cl_link: cl_link.map(str::to_owned),
            ref_name: ref_name.map(str::to_owned),
            head_revision: cl_link.map(|_| 1),
        };

        // Explicit refs/cl/<link> -> explicit force refspec for real libra CLI
        let explicit_cl = base_source(Some("CL123456"), Some("refs/cl/CL123456"));
        let eff = resolve_effective_ref_name(&explicit_cl)
            .expect("explicit cl ref")
            .expect("some");
        assert_eq!(eff, "refs/cl/CL123456");
        assert_eq!(
            format_fetch_refspec(&eff).expect("cl refspec"),
            "+refs/cl/CL123456:refs/remotes/origin/cl/CL123456"
        );

        // Derived refs/cl/<cl_link> when ref_name is None and cl_link is Some
        let derived_cl = base_source(Some("CL987654"), None);
        let eff_derived = resolve_effective_ref_name(&derived_cl)
            .expect("derived cl ref")
            .expect("some");
        assert_eq!(eff_derived, "refs/cl/CL987654");
        assert_eq!(
            format_fetch_refspec(&eff_derived).expect("derived cl refspec"),
            "+refs/cl/CL987654:refs/remotes/origin/cl/CL987654"
        );

        // Existing branch / refs/heads / refs/mr remain unchanged
        assert_eq!(format_fetch_refspec("main").expect("main"), "main");
        assert_eq!(
            format_fetch_refspec("refs/heads/main").expect("heads"),
            "refs/heads/main"
        );
        assert_eq!(
            format_fetch_refspec("refs/mr/42").expect("mr"),
            "refs/mr/42"
        );

        // Neither ref_name nor cl_link -> None
        assert_eq!(
            resolve_effective_ref_name(&base_source(None, None)).expect("none"),
            None
        );

        // Reject unsafe cl_link and unsafe ref_name inputs
        for bad_link in ["", "-flag", "../escape", "cl/nested", "cl:dst"] {
            assert!(
                resolve_effective_ref_name(&base_source(Some(bad_link), None)).is_err(),
                "expected bad cl_link '{bad_link}' to be rejected"
            );
        }
        for bad_ref in [
            "refs/",
            "refs/HEAD",
            "refs/cl/HEAD",
            "refs/cl/a:b",
            "refs/cl/*",
            "refs/cl//double",
            "refs/cl/trailing/",
            "-bad",
        ] {
            assert!(
                format_fetch_refspec(bad_ref).is_err(),
                "expected bad ref_name '{bad_ref}' to be rejected"
            );
        }
    }

    #[test]
    fn compose_remote_url_validates_repo_path_and_rejects_injection() {
        let base = Url::parse("http://mega2:8000").expect("base");
        let ok = compose_trusted_remote_url(&base, "/project/orion2").expect("valid");
        assert_eq!(ok.as_str(), "http://mega2:8000/project/orion2");

        let base_with_prefix = Url::parse("https://mega2.internal/git/").expect("base");
        let ok2 = compose_trusted_remote_url(&base_with_prefix, "/team/app").expect("valid2");
        assert_eq!(ok2.as_str(), "https://mega2.internal/git/team/app");

        for bad in [
            "",
            "relative/path",
            "/repo@evil.com",
            "/repo?token=1",
            "/repo#frag",
            "/repo with space",
            "/repo/../escape",
            "/repo\\win",
        ] {
            assert!(
                compose_trusted_remote_url(&base, bad).is_err(),
                "expected repo_path '{bad}' to be rejected"
            );
        }
    }

    #[test]
    fn missing_source_ref_and_secret_redaction_behave_safely() {
        let base = Url::parse("http://mega2:8000").expect("base");
        let fetcher = LibraFetcher::new(
            base,
            Some("ci-bot".to_owned()),
            Some(PathBuf::from("/run/secrets/mega_token")),
        )
        .expect("fetcher");

        let err = fetcher
            .compose_remote_url(None)
            .expect_err("None source must return missing_source_ref");
        assert!(matches!(err, LibraError::MissingSourceRef));
        assert_eq!(err.error_code(), Some("missing_source_ref"));

        let dbg = format!("{fetcher:?}");
        assert!(!dbg.contains("/run/secrets/mega_token"));
        assert!(dbg.contains("[REDACTED]"));

        assert_eq!(
            redact_secret("auth failed for secret-tok-123!", Some("secret-tok-123")),
            "auth failed for [REDACTED]!"
        );
    }

    #[tokio::test]
    async fn auth_cleanup_guard_propagates_setup_self_delete_error_and_handles_setup_wait_timeout()
    {
        // Case 1: setup self-delete fails -> guard observes error, still deletes auth dir, and returns Err.
        let tmp = tempfile::tempdir().expect("tempdir");
        let auth_dir = tmp.path().join("auth-self-delete-err");
        std::fs::create_dir_all(&auth_dir).expect("mkdir");
        let coord = std::sync::Arc::new(AuthDirCoord::new());
        assert!(coord.try_begin_setup());

        let mut guard = AuthDirCleanupGuard::new(auth_dir.clone(), std::sync::Arc::clone(&coord));
        let coord_clone = std::sync::Arc::clone(&coord);
        let producer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(coord_clone.finish_setup());
            coord_clone.mark_setup_done(Err("simulated self-delete failure".to_owned()));
        });

        let err = guard
            .cleanup_now_async_with_timeouts(Duration::from_secs(1), Duration::from_secs(1))
            .await
            .expect_err("must propagate setup self-delete error");
        producer.await.expect("producer");
        assert!(
            err.to_string().contains("simulated self-delete failure"),
            "unexpected error: {err}"
        );
        assert!(
            !auth_dir.exists(),
            "guard must still remove auth_dir even when setup reported an error"
        );

        // Case 2: waiting for setup times out -> guard STILL runs its own removal and returns TimedOut.
        let auth_dir2 = tmp.path().join("auth-setup-wait-timeout");
        std::fs::create_dir_all(&auth_dir2).expect("mkdir2");
        let coord2 = std::sync::Arc::new(AuthDirCoord::new());
        assert!(coord2.try_begin_setup());

        let mut guard2 =
            AuthDirCleanupGuard::new(auth_dir2.clone(), std::sync::Arc::clone(&coord2));
        let err2 = guard2
            .cleanup_now_async_with_timeouts(Duration::from_millis(25), Duration::from_secs(1))
            .await
            .expect_err("must return TimedOut when setup wait expires");
        assert_eq!(err2.kind(), io::ErrorKind::TimedOut);
        assert!(
            !auth_dir2.exists(),
            "guard must still execute its own removal even when setup wait times out"
        );
        // Complete setup so Drop does not wait needlessly.
        assert!(coord2.finish_setup());
        coord2.mark_setup_done(Ok(()));

        // Case 3: waiting for setup times out AND direct removal fails (e.g. symlink) ->
        // still returns TimedOut and preserves the direct removal error detail.
        let real_target = tmp.path().join("real-target");
        std::fs::create_dir_all(&real_target).expect("mkdir target");
        let auth_link = tmp.path().join("auth-symlink-timeout");
        std::os::unix::fs::symlink(&real_target, &auth_link).expect("symlink");
        let coord3 = std::sync::Arc::new(AuthDirCoord::new());
        assert!(coord3.try_begin_setup());

        let mut guard3 =
            AuthDirCleanupGuard::new(auth_link.clone(), std::sync::Arc::clone(&coord3));
        let err3 = guard3
            .cleanup_now_async_with_timeouts(Duration::from_millis(25), Duration::from_secs(1))
            .await
            .expect_err("must return TimedOut when setup wait expires even if removal fails");
        assert_eq!(err3.kind(), io::ErrorKind::TimedOut);
        let err3_msg = err3.to_string();
        assert!(
            err3_msg.contains("waiting for auth dir setup task"),
            "expected setup-wait timeout context in error: {err3_msg}"
        );
        assert!(
            err3_msg.contains("direct removal also failed"),
            "expected removal failure context in error: {err3_msg}"
        );
        assert!(
            err3_msg.contains("refusing to delete symlinked auth_dir"),
            "expected symlink removal error detail in error: {err3_msg}"
        );
        assert!(coord3.finish_setup());
        coord3.mark_setup_done(Ok(()));
    }
}
