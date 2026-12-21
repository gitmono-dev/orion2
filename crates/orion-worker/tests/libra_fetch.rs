use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use orion_contracts::TaskSourceRef;
use orion_worker::{
    CancellationToken, LibraError, LibraFetcher, WorkspaceBackend, WorkspaceManager,
};
use url::Url;

const TIP_COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OLD_COMMIT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const MISSING_COMMIT: &str = "cccccccccccccccccccccccccccccccccccccccc";

/// Builds a deterministic executable fake `libra` binary script inside `dir` that records
/// every invocation's argv, env (`LIBRA_NO_HOOKS`, `HOME`, `XDG_CONFIG_HOME`,
/// `LIBRA_CONFIG_GLOBAL_DB`), and stdin token, and simulates:
/// - `init --vault false`
/// - `remote add origin <url>`
/// - `auth login --host <host> --username <user> --with-token` (stores token inside `$HOME/.cred`)
/// - `fetch origin <ref> --depth 1` (populates TIP_COMMIT only)
/// - `fetch origin` (populates both TIP_COMMIT and OLD_COMMIT)
/// - `rev-parse --verify <rev>`
/// - `switch --detach <sha>` (writes HEAD + checked-out marker file into cwd)
fn write_fake_libra_script(dir: &Path, sleep_on_fetch_secs: Option<u64>) -> (PathBuf, PathBuf) {
    let log_file = dir.join("invocations.log");
    let script_path = dir.join("fake-libra");
    let sleep_cmd = sleep_on_fetch_secs
        .map(|s| format!("sleep {s}"))
        .unwrap_or_default();

    let script = format!(
        r#"#!/usr/bin/env bash
set -euo pipefail
LOG="{log}"
printf 'ARGS=%s | HOOKS=%s | HOME=%s | XDG=%s | GDB=%s | CWD=%s | LEAK=%s\n' \
  "$*" "${{LIBRA_NO_HOOKS:-}}" "${{HOME:-}}" "${{XDG_CONFIG_HOME:-}}" "${{LIBRA_CONFIG_GLOBAL_DB:-}}" "$PWD" "${{ORION_TEST_AMBIENT_SECRET:-}}" >> "$LOG"

cmd="$1"
shift
case "$cmd" in
  init)
    mkdir -p .libra_mock
    ;;
  remote)
    # remote add origin <url>
    printf '%s\n' "$3" > .libra_mock/remote_url
    ;;
  auth)
    # auth login --host <h> --username <u> --with-token
    IFS= read -r token || true
    mkdir -p "$HOME"
    printf '%s\n' "$token" > "$HOME/.token_received"
    printf 'AUTH_STDIN=%s\n' "$token" >> "$LOG"
    ;;
  fetch)
    {sleep_cmd}
    if printf '%s\n' "$*" | grep -q -- '--depth'; then
      printf '%s\n' "{tip}" >> .libra_mock/commits
    else
      printf '%s\n%s\n' "{tip}" "{old}" >> .libra_mock/commits
    fi
    ;;
  rev-parse)
    # rev-parse --verify <spec>
    spec="$2"
    if [ "$spec" = "HEAD" ]; then
      if [ -f .libra_mock/HEAD ]; then
        cat .libra_mock/HEAD
        exit 0
      fi
      exit 128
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
    # switch --detach <sha>
    sha="$2"
    if [ -f .libra_mock/commits ] && grep -Fxq "$sha" .libra_mock/commits; then
      printf '%s\n' "$sha" > .libra_mock/HEAD
      printf 'checked-out-%s\n' "$sha" > checked_out.txt
      exit 0
    fi
    echo "commit not found" >&2
    exit 128
    ;;
  *)
    echo "unknown cmd: $cmd" >&2
    exit 2
    ;;
esac
"#,
        log = log_file.display(),
        sleep_cmd = sleep_cmd,
        tip = TIP_COMMIT,
        old = OLD_COMMIT,
    );

    fs::write(&script_path, script).expect("write fake libra");
    fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).expect("chmod +x");
    (script_path, log_file)
}

fn prepare_workspace(root: &Path, attempt_id: &str) -> orion_worker::AttemptWorkspace {
    let mgr = WorkspaceManager::new(
        root.join("work"),
        root.join("cache"),
        WorkspaceBackend::Libra,
    )
    .expect("mgr")
    .with_min_free_space_bytes(1);
    mgr.prepare_attempt(attempt_id).expect("prepare attempt")
}

#[tokio::test]
async fn tip_commit_uses_shallow_fetch_isolates_auth_sets_no_hooks_and_deletes_auth_dir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (fake_libra, log_file) = write_fake_libra_script(dir.path(), None);
    let token_file = dir.path().join("mega.token");
    fs::write(&token_file, "super-secret-mega-token\n").expect("write token");

    let ws = prepare_workspace(dir.path(), "att_tip_01");
    let fetcher = LibraFetcher::new(
        Url::parse("http://mega2:8000").expect("url"),
        Some("orion-ci".to_owned()),
        Some(token_file),
    )
    .expect("fetcher")
    .with_libra_bin(fake_libra);

    let source = TaskSourceRef {
        repo_path: "/project/orion2".to_owned(),
        commit_sha: TIP_COMMIT.to_owned(),
        cl_link: None,
        ref_name: Some("refs/heads/main".to_owned()),
        head_revision: None,
    };
    let cancel = CancellationToken::new();

    let res = fetcher
        .fetch_checkout(&ws, Some(&source), &cancel)
        .await
        .expect("tip checkout must succeed");
    assert_eq!(res.commit_sha, TIP_COMMIT);
    assert_eq!(res.remote_url, "http://mega2:8000/project/orion2");
    assert!(!res.used_full_fetch_fallback);
    assert_eq!(
        fs::read_to_string(ws.src_dir.join("checked_out.txt")).expect("read checkout"),
        format!("checked-out-{TIP_COMMIT}\n")
    );

    // Private auth directory MUST be deleted immediately after checkout!
    assert!(
        !ws.auth_dir.exists(),
        "private auth_dir must be deleted immediately after checkout"
    );

    // Verify LIBRA_NO_HOOKS=1, isolated HOME/XDG/LIBRA_CONFIG_GLOBAL_DB under private auth_dir,
    // and stdin token auth (never on argv!).
    let log = fs::read_to_string(&log_file).expect("read log");
    let auth_dir_str = ws.auth_dir.to_string_lossy();
    assert!(log.contains("HOOKS=1"));
    assert!(log.contains("LEAK=\n") || !log.contains("AMBIENT_LEAKED_VALUE"));
    assert!(log.contains(&format!("HOME={auth_dir_str}")));
    assert!(log.contains(&format!("XDG={auth_dir_str}/xdg_config")));
    assert!(log.contains(&format!("GDB={auth_dir_str}/libra_global.db")));
    assert!(log.contains("ARGS=auth login --host mega2:8000 --username orion-ci --with-token"));
    assert!(log.contains("AUTH_STDIN=super-secret-mega-token"));
    for line in log.lines() {
        if line.starts_with("ARGS=") {
            assert!(
                !line.contains("super-secret-mega-token"),
                "token must NEVER appear in command argv: {line}"
            );
        }
    }
}

#[tokio::test]
async fn older_commit_falls_back_from_shallow_to_full_fetch_and_checks_out_exact_sha() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (fake_libra, log_file) = write_fake_libra_script(dir.path(), None);
    let ws = prepare_workspace(dir.path(), "att_old_02");
    let fetcher = LibraFetcher::new(Url::parse("http://mega2:8000").expect("url"), None, None)
        .expect("fetcher")
        .with_libra_bin(fake_libra);

    let source = TaskSourceRef {
        repo_path: "/project/orion2".to_owned(),
        commit_sha: OLD_COMMIT.to_owned(),
        cl_link: Some("cl42".to_owned()),
        ref_name: Some("refs/heads/main".to_owned()),
        head_revision: Some(1),
    };
    let cancel = CancellationToken::new();

    let res = fetcher
        .fetch_checkout(&ws, Some(&source), &cancel)
        .await
        .expect("old commit checkout must succeed via stage-2 full fetch");
    assert_eq!(res.commit_sha, OLD_COMMIT);
    assert!(res.used_full_fetch_fallback);
    assert_eq!(
        fs::read_to_string(ws.src_dir.join("checked_out.txt")).expect("read checkout"),
        format!("checked-out-{OLD_COMMIT}\n")
    );
    assert!(!ws.auth_dir.exists());

    let log = fs::read_to_string(&log_file).expect("read log");
    assert!(log.contains("ARGS=fetch origin refs/heads/main --depth 1"));
    assert!(log.contains("ARGS=fetch origin refs/heads/main |"));
    assert!(log.contains(&format!("ARGS=switch --detach {OLD_COMMIT}")));
}

#[tokio::test]
async fn missing_commit_returns_commit_not_found_and_still_cleans_auth_dir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (fake_libra, _) = write_fake_libra_script(dir.path(), None);
    let token_file = dir.path().join("mega.token");
    fs::write(&token_file, "tok-missing-case\n").expect("write token");

    let ws = prepare_workspace(dir.path(), "att_miss_03");
    let fetcher = LibraFetcher::new(
        Url::parse("http://mega2:8000").expect("url"),
        Some("ci".to_owned()),
        Some(token_file),
    )
    .expect("fetcher")
    .with_libra_bin(fake_libra);

    let source = TaskSourceRef {
        repo_path: "/project/orion2".to_owned(),
        commit_sha: MISSING_COMMIT.to_owned(),
        cl_link: None,
        ref_name: Some("refs/heads/main".to_owned()),
        head_revision: None,
    };
    let cancel = CancellationToken::new();

    let err = fetcher
        .fetch_checkout(&ws, Some(&source), &cancel)
        .await
        .expect_err("missing commit must fail");
    assert!(matches!(err, LibraError::CommitNotFound { .. }));
    assert_eq!(err.error_code(), Some("commit_not_found"));
    assert!(!ws.auth_dir.exists(), "auth_dir must be cleaned on failure");
}

#[tokio::test]
async fn cancellation_aborts_running_libra_subprocess_promptly_and_cleans_auth_dir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (fake_libra, _) = write_fake_libra_script(dir.path(), Some(10));
    let ws = prepare_workspace(dir.path(), "att_cancel_04");
    let fetcher = LibraFetcher::new(Url::parse("http://mega2:8000").expect("url"), None, None)
        .expect("fetcher")
        .with_libra_bin(fake_libra);

    let source = TaskSourceRef {
        repo_path: "/project/orion2".to_owned(),
        commit_sha: TIP_COMMIT.to_owned(),
        cl_link: None,
        ref_name: Some("refs/heads/main".to_owned()),
        head_revision: None,
    };
    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        cancel_trigger.cancel();
    });

    let start = Instant::now();
    let err = fetcher
        .fetch_checkout(&ws, Some(&source), &cancel)
        .await
        .expect_err("cancelled fetch must abort");
    let elapsed = start.elapsed();

    assert!(matches!(err, LibraError::Cancelled));
    assert!(
        elapsed < Duration::from_secs(2),
        "cancellation must interrupt slow libra fetch promptly, took {elapsed:?}"
    );
    assert!(
        !ws.auth_dir.exists(),
        "auth_dir must be cleaned on cancellation"
    );
}

#[tokio::test]
async fn timeout_and_missing_source_and_illegal_repo_path_fail_closed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (fake_libra, _) = write_fake_libra_script(dir.path(), Some(10));
    let ws = prepare_workspace(dir.path(), "att_timeout_05");
    let fetcher = LibraFetcher::new(Url::parse("http://mega2:8000").expect("url"), None, None)
        .expect("fetcher")
        .with_libra_bin(fake_libra)
        .with_timeout(Duration::from_millis(200))
        .expect("timeout");

    let cancel = CancellationToken::new();

    // 1. Missing source -> missing_source_ref AND private auth_dir is STILL cleaned up immediately!
    let err_missing = fetcher
        .fetch_checkout(&ws, None, &cancel)
        .await
        .expect_err("None source must fail");
    assert!(matches!(err_missing, LibraError::MissingSourceRef));
    assert_eq!(err_missing.error_code(), Some("missing_source_ref"));
    assert!(
        !ws.auth_dir.exists(),
        "private auth_dir must be removed even on early missing_source_ref error"
    );

    // 2. Illegal repo_path -> InvalidInput AND auth_dir cleaned
    let ws_bad = prepare_workspace(dir.path(), "att_bad_path_05b");
    let bad_source = TaskSourceRef {
        repo_path: "/project/../evil@host".to_owned(),
        commit_sha: TIP_COMMIT.to_owned(),
        cl_link: None,
        ref_name: None,
        head_revision: None,
    };
    let err_bad_path = fetcher
        .fetch_checkout(&ws_bad, Some(&bad_source), &cancel)
        .await
        .expect_err("illegal repo_path must fail");
    assert!(matches!(err_bad_path, LibraError::InvalidInput { .. }));
    assert!(!ws_bad.auth_dir.exists());

    // 3. Slow fetch hits overall timeout and cleans auth_dir
    let ws2 = prepare_workspace(dir.path(), "att_timeout_06");
    let ok_source = TaskSourceRef {
        repo_path: "/project/orion2".to_owned(),
        commit_sha: TIP_COMMIT.to_owned(),
        cl_link: None,
        ref_name: Some("refs/heads/main".to_owned()),
        head_revision: None,
    };
    let start = Instant::now();
    let err_timeout = fetcher
        .fetch_checkout(&ws2, Some(&ok_source), &cancel)
        .await
        .expect_err("slow fetch must time out");
    assert!(matches!(err_timeout, LibraError::Timeout { .. }));
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(!ws2.auth_dir.exists());
}

#[tokio::test]
async fn descendant_holding_stdout_open_is_bounded_by_deadline_and_dropped_future_cleans_auth() {
    let dir = tempfile::tempdir().expect("tempdir");

    // 1. Fake libra whose `init` spawns a background `sleep 30` holding stdout open after leader exits!
    let rogue_script = dir.path().join("rogue-libra");
    fs::write(
        &rogue_script,
        "#!/usr/bin/env bash\nset -euo pipefail\nsleep 30 &\nexit 0\n",
    )
    .expect("write rogue script");
    fs::set_permissions(&rogue_script, fs::Permissions::from_mode(0o755)).expect("chmod +x");

    let ws = prepare_workspace(dir.path(), "att_rogue_07");
    let fetcher = LibraFetcher::new(Url::parse("http://mega2:8000").expect("url"), None, None)
        .expect("fetcher")
        .with_libra_bin(rogue_script)
        .with_timeout(Duration::from_millis(200))
        .expect("timeout");
    let source = TaskSourceRef {
        repo_path: "/project/orion2".to_owned(),
        commit_sha: TIP_COMMIT.to_owned(),
        cl_link: None,
        ref_name: Some("refs/heads/main".to_owned()),
        head_revision: None,
    };
    let cancel = CancellationToken::new();

    let start = Instant::now();
    let err = fetcher
        .fetch_checkout(&ws, Some(&source), &cancel)
        .await
        .expect_err("descendant holding stdout open must time out under overall deadline");
    assert!(matches!(err, LibraError::Timeout { .. }));
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "output drain must be bounded by overall deadline, took {:?}",
        start.elapsed()
    );
    assert!(!ws.auth_dir.exists());

    // 2. Dropping the checkout future mid-flight must still clean `auth_dir` via RAII Drop guard.
    let (slow_libra, _) = write_fake_libra_script(dir.path(), Some(10));
    let ws_drop = prepare_workspace(dir.path(), "att_drop_08");
    let fetcher_drop = LibraFetcher::new(Url::parse("http://mega2:8000").expect("url"), None, None)
        .expect("fetcher")
        .with_libra_bin(slow_libra);
    let cancel_drop = CancellationToken::new();
    {
        let fut = fetcher_drop.fetch_checkout(&ws_drop, Some(&source), &cancel_drop);
        let _ = tokio::time::timeout(Duration::from_millis(120), fut).await;
    }
    // Drop schedules async bounded cleanup on the Tokio runtime; wait briefly for completion.
    let drop_deadline = Instant::now() + Duration::from_secs(2);
    while ws_drop.auth_dir.exists() && Instant::now() < drop_deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        !ws_drop.auth_dir.exists(),
        "dropping fetch_checkout future must remove private auth_dir via non-blocking Drop guard"
    );

    // 3. A descendant that closes stdio and tries to outlive a successful `libra` command MUST
    // still be killed by `pg_guard.kill_group()` before `run_libra_cmd` returns!
    let pid_file = dir.path().join("detached_descendant.pid");
    let (base_libra, _) = write_fake_libra_script(dir.path(), None);
    let wrapper_libra = dir.path().join("detached-wrapper-libra");
    let wrapper_script = format!(
        "#!/usr/bin/env bash\nset -euo pipefail\nif [ \"${{1:-}}\" = \"init\" ]; then\n  sleep 30 </dev/null >/dev/null 2>&1 &\n  printf '%s' \"$!\" > \"{}\"\nfi\nexec \"{}\" \"$@\"\n",
        pid_file.display(),
        base_libra.display()
    );
    fs::write(&wrapper_libra, wrapper_script).expect("write wrapper");
    fs::set_permissions(&wrapper_libra, fs::Permissions::from_mode(0o755)).expect("chmod +x");

    let ws_bg = prepare_workspace(dir.path(), "att_detached_bg_09");
    let fetcher_bg = LibraFetcher::new(Url::parse("http://mega2:8000").expect("url"), None, None)
        .expect("fetcher")
        .with_libra_bin(wrapper_libra);
    let cancel_bg = CancellationToken::new();
    fetcher_bg
        .fetch_checkout(&ws_bg, Some(&source), &cancel_bg)
        .await
        .expect("checkout succeeds");

    let desc_pid: i32 = fs::read_to_string(&pid_file)
        .expect("read pid file")
        .trim()
        .parse()
        .expect("parse pid");
    // Give kernel a brief moment to reap the SIGKILLed descendant.
    let mut alive = true;
    for _ in 0..40 {
        // SAFETY: `kill(pid, 0)` only checks process existence.
        let rc = unsafe { libc::kill(desc_pid, 0) };
        if rc != 0 {
            alive = false;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !alive,
        "detached descendant pid {desc_pid} must be killed when libra subprocess exits"
    );
}
