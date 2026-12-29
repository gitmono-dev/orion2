use std::path::{Path, PathBuf};
use std::process::Command;

use orion_test_support::InfraSession;

static SMOKE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct ScratchDir(PathBuf);

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct ProxyOutage {
    _scratch: ScratchDir,
    docker: PathBuf,
    path: std::ffi::OsString,
    marker: PathBuf,
    log: PathBuf,
}

impl ProxyOutage {
    fn new(root: &Path, run_id: &str) -> Self {
        use std::io::Write;
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

        assert!(
            run_id.len() <= 49
                && run_id
                    .as_bytes()
                    .first()
                    .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                && run_id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            "invalid test run identifier"
        );
        let original_path = std::env::var_os("PATH").expect("PATH is required");
        let docker = std::env::split_paths(&original_path)
            .map(|dir| dir.join("docker"))
            .find(|path| {
                path.metadata().is_ok_and(|metadata| {
                    metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
                })
            })
            .expect("docker executable is required")
            .canonicalize()
            .expect("resolve docker executable");
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "orion2-prd48-{run_id}-{}-{nonce}",
            std::process::id()
        ));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .expect("create isolated proxy fixture");
        let scratch = ScratchDir(dir);
        let adapter = scratch.0.join("docker");
        let mut output = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(adapter)
            .expect("create isolated proxy adapter");
        output
            .write_all(
                br##"#!/bin/sh
set -eu
if [ "$#" -eq 2 ] && [ "$1" = restart ] && [ "$2" = "orion2-staging-proxy-${RUN_ID}" ]; then
  [ -f "$ORION_PRD48_LOG" ] || exit 1
  pattern='^staging reconnect attempt=[1-5] stage=(connect_or_upgrade|register_send|assignment|assignment_mismatch|attempt_timeout)$'
  before=$(grep -Ec "$pattern" "$ORION_PRD48_LOG" || true)
  sample() {
    failures=$(grep -Ec "$pattern" "$ORION_PRD48_LOG" || true)
    python3 -c 'import sys,time; print(time.monotonic_ns() // 1000000, int(sys.argv[1]))' "$failures" >> "$ORION_PRD48_MARKER.timing"
  }
  sample
  "$ORION_PRD48_DOCKER" stop --time 1 "$2" >/dev/null
  stopped_at=$(python3 -c 'import time; print(time.monotonic_ns())')
  sample
  found=0
  i=0
  while [ "$i" -lt 150 ]; do
    after=$(grep -Ec "$pattern" "$ORION_PRD48_LOG" || true)
    if [ "$after" -gt "$before" ]; then
      found=1
      break
    fi
    i=$((i + 1))
    sleep 0.1
  done
  [ "$found" -eq 1 ] || exit 1
  printf 'observed\n' > "$ORION_PRD48_MARKER"
  python3 - "$stopped_at" <<'PY'
import sys
import time

deadline = int(sys.argv[1]) + 2_000_000_000
while (remaining := deadline - time.monotonic_ns()) > 0:
    time.sleep(remaining / 1_000_000_000)
PY
  printf 'outage-complete\n' >> "$ORION_PRD48_MARKER"
  sleep 3
  printf 'startup-delayed\n' >> "$ORION_PRD48_MARKER"
  sample
  "$ORION_PRD48_DOCKER" start "$2" >/dev/null
  sample
  printf 'started\n' >> "$ORION_PRD48_MARKER"
  printf 'staging reconnect attempt=1 stage=connect_or_upgrade UNTRUSTED_DIAGNOSTIC_SENTINEL\n' >> "$ORION_PRD48_LOG"
  exit 0
fi
exec "$ORION_PRD48_DOCKER" "$@"
"##,
            )
            .expect("write isolated proxy adapter");
        let path = std::env::join_paths(
            std::iter::once(scratch.0.clone()).chain(std::env::split_paths(&original_path)),
        )
        .expect("build isolated fixture PATH");
        Self {
            marker: scratch.0.join("marker"),
            log: root
                .join(".tmp/test-infra")
                .join(run_id)
                .join("staging-worker-reconnect/reconnect.log"),
            _scratch: scratch,
            docker,
            path,
        }
    }
}

fn reconnect_diagnostics(text: &str) -> Vec<String> {
    let stages = [
        "connect_or_upgrade",
        "register_send",
        "assignment",
        "assignment_mismatch",
        "attempt_timeout",
    ];
    let mut diagnostics = Vec::new();
    for line in text.lines() {
        for attempt in 1..=5 {
            for stage in stages {
                let allowed = format!("staging reconnect attempt={attempt} stage={stage}");
                if line == allowed {
                    diagnostics.push(allowed);
                }
            }
        }
    }
    diagnostics
}

fn safe_smoke_failures(text: &str) -> Vec<&'static str> {
    const CAUSES: &[&str] = &[
        "RUN_ID is required and must be valid",
        "staging worker work directory already exists",
        "staging listen address is invalid",
        "staging listen address is not approved",
        "staging listen port is invalid",
        "staging proxy container already exists",
        "staging binaries must be explicit executable regular files",
        "staging server did not become ready",
        "staging TLS proxy did not become ready",
        "protocol task creation failed",
        "protocol task was not accepted",
        "protocol response ID is invalid",
        "staging long task did not reach acknowledged running state",
        "initial lease was not recorded",
        "protocol Ping/Pong extended the business lease",
        "business heartbeat did not extend the lease",
        "staging worker did not reconnect and complete within the configured limit",
        "reconnected task did not complete with one lease and bounded output",
        "reconnect duplicated the lease or did not create a replacement session",
        "staging worker log contains a token",
        "staging worker log contains a private address",
        "staging worker log contains an authorization header",
        "staging worker log contains a payload",
        "staging reconnect diagnostics unavailable",
    ];
    text.lines()
        .filter_map(|line| CAUSES.iter().copied().find(|cause| *cause == line))
        .take(5)
        .collect()
}

#[test]
fn prd48_smoke_failure_causes_are_allowlisted() {
    let text = concat!(
        "staging long task did not reach acknowledged running state\n",
        "staging long task did not reach acknowledged running state UNTRUSTED_DETAIL\n",
        "UNTRUSTED_DETAIL\n",
    );
    assert_eq!(
        safe_smoke_failures(text),
        ["staging long task did not reach acknowledged running state"]
    );
}

#[test]
fn prd48_setup_and_task_failure_causes_are_allowlisted() {
    let text = concat!(
        "protocol task creation failed UNTRUSTED_DETAIL\n",
        "protocol task creation failed\n",
        "protocol task was not accepted\n",
        "protocol response ID is invalid\n",
        "staging listen address is not approved\n",
        "staging listen port is invalid\n",
    );
    assert_eq!(
        safe_smoke_failures(text),
        [
            "protocol task creation failed",
            "protocol task was not accepted",
            "protocol response ID is invalid",
            "staging listen address is not approved",
            "staging listen port is invalid",
        ]
    );
}

fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    path.is_absolute()
        && path.symlink_metadata().is_ok_and(|metadata| {
            metadata.file_type().is_file() && metadata.permissions().mode() & 0o111 != 0
        })
}

#[test]
#[ignore = "requires test infrastructure"]
fn prd20_secure_client_tls_jwt_fd_and_binary_locations() {
    let _guard = SMOKE_LOCK.lock().expect("staging smoke lock");
    let session = InfraSession::from_env().expect("test infra");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root");
    let server = PathBuf::from(std::env::var("ORION_SERVER_BIN").expect("explicit server binary"));
    let worker = PathBuf::from(env!("CARGO_BIN_EXE_staging-worker"));
    assert!(executable(&server), "explicit server binary is invalid");
    assert!(executable(&worker), "own staging-worker binary is invalid");

    let output = Command::new(root.join("scripts/deploy/staging-worker-smoke.sh"))
        .arg("secure")
        .env("ORION_SERVER_BIN", &server)
        .env("ORION_STAGING_WORKER_BIN", &worker)
        .output()
        .expect("run secure staging-worker smoke");
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "secure staging-worker smoke failed: {text}"
    );
    for expected in [
        "staging worker secure transport ok",
        "staging worker rejected: wrong-ca",
        "staging worker rejected: wrong-scope",
        "staging worker rejected: expired",
        "staging worker rejected: wrong-trust",
        "staging worker rejected: unprotected-fd",
        "staging worker registration verified",
    ] {
        assert!(text.contains(expected), "missing {expected}");
    }
    assert!(!text.contains("192.168.1.30"));
    assert!(!text.contains("Bearer "));
    assert!(!text.contains(session.jwt_hmac_secret()));
}

#[test]
#[ignore = "requires test infrastructure"]
fn prd58_protocol_completes_task_with_bounded_frames_and_cleanup() {
    let _guard = SMOKE_LOCK.lock().expect("staging smoke lock");
    let session = InfraSession::from_env().expect("test infra");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root");
    let server = PathBuf::from(std::env::var("ORION_SERVER_BIN").expect("explicit server binary"));
    let worker = PathBuf::from(env!("CARGO_BIN_EXE_staging-worker"));
    assert!(executable(&server), "explicit server binary is invalid");
    assert!(executable(&worker), "own staging-worker binary is invalid");

    let output = Command::new(root.join("scripts/deploy/staging-worker-smoke.sh"))
        .arg("protocol")
        .env("ORION_SERVER_BIN", &server)
        .env("ORION_STAGING_WORKER_BIN", &worker)
        .output()
        .expect("run staging-worker protocol smoke");
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "staging-worker protocol smoke failed: {text}"
    );
    for expected in [
        "staging worker protocol verified",
        "staging worker protocol smoke ok",
    ] {
        assert!(text.contains(expected), "missing {expected}");
    }
    assert!(!text.contains("orion2 staging protocol output"));
    assert!(!text.contains("192.168.1.30"));
    assert!(!text.contains("Bearer "));
    assert!(!text.contains(session.jwt_hmac_secret()));
}

#[test]
#[ignore = "requires test infrastructure"]
fn prd64_retry_preserves_original_logs_and_matches_target_rows() {
    let _guard = SMOKE_LOCK.lock().expect("staging smoke lock");
    let session = InfraSession::from_env().expect("test infra");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root");
    let server = PathBuf::from(std::env::var("ORION_SERVER_BIN").expect("explicit server binary"));
    let worker = PathBuf::from(env!("CARGO_BIN_EXE_staging-worker"));
    assert!(executable(&server), "explicit server binary is invalid");
    assert!(executable(&worker), "own staging-worker binary is invalid");
    let record_root = root.join(".tmp/test-infra").join(session.run_id());
    std::fs::create_dir_all(&record_root).expect("create run-scoped source record root");

    let output = Command::new(root.join("scripts/deploy/staging-worker-smoke.sh"))
        .arg("retry-targets")
        .env("ORION_SERVER_BIN", &server)
        .env("ORION_STAGING_WORKER_BIN", &worker)
        .env("ORION_STAGING_RECORD_ROOT", record_root)
        .output()
        .expect("run staging-worker retry-targets smoke");
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "staging-worker retry-targets smoke failed: {text}"
    );
    for expected in [
        "staging-retry-source: sha256 verified and read back",
        "local staging retry: original-failed log-sequence=1 cursor=complete",
        "local staging retry: original-log=preserved retry-attempt=new lease=distinct targets=database-match",
        "staging worker retry-targets smoke ok",
    ] {
        assert!(text.contains(expected), "missing {expected}");
    }
    assert!(!text.contains("orion2 staging protocol output"));
    assert!(!text.contains("192.168.1.30"));
    assert!(!text.contains("Bearer "));
    assert!(!text.contains(session.jwt_hmac_secret()));
}

#[test]
#[ignore = "requires test infrastructure"]
fn prd65_sse_resumes_three_history_pages_without_duplicates_or_gaps() {
    let _guard = SMOKE_LOCK.lock().expect("staging smoke lock");
    let session = InfraSession::from_env().expect("test infra");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root");
    let server = PathBuf::from(std::env::var("ORION_SERVER_BIN").expect("explicit server binary"));
    let worker = PathBuf::from(env!("CARGO_BIN_EXE_staging-worker"));
    assert!(executable(&server), "explicit server binary is invalid");
    assert!(executable(&worker), "own staging-worker binary is invalid");
    let record_root = root.join(".tmp/test-infra").join(session.run_id());
    std::fs::create_dir_all(&record_root).expect("create run-scoped source record root");

    let output = Command::new(root.join("scripts/deploy/staging-worker-smoke.sh"))
        .arg("sse")
        .env("ORION_SERVER_BIN", &server)
        .env("ORION_STAGING_WORKER_BIN", &worker)
        .env("ORION_STAGING_RECORD_ROOT", record_root)
        .output()
        .expect("run staging-worker SSE smoke");
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "staging-worker SSE smoke failed: {text}"
    );
    for expected in [
        "staging-sse-source: sha256 verified and read back",
        "local staging sse: pages=3 disconnect=101 resume=102 chunks=201 unique=201 complete=201",
        "staging worker sse pages=3 disconnect-resume=exact bounded=ok",
        "staging worker sse smoke ok",
    ] {
        assert!(text.contains(expected), "missing {expected}");
    }
    assert!(!text.contains("orion2 staging protocol output"));
    assert!(!text.contains("192.168.1.30"));
    assert!(!text.contains("Bearer "));
    assert!(!text.contains(session.jwt_hmac_secret()));
}

#[test]
#[ignore = "requires test infrastructure"]
fn prd67_restart_fences_replays_active_only_and_rejects_stale_completion() {
    let _guard = SMOKE_LOCK.lock().expect("staging smoke lock");
    let session = InfraSession::from_env().expect("test infra");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root");
    let server = PathBuf::from(std::env::var("ORION_SERVER_BIN").expect("explicit server binary"));
    let worker = PathBuf::from(env!("CARGO_BIN_EXE_staging-worker"));
    assert!(executable(&server), "explicit server binary is invalid");
    assert!(executable(&worker), "own staging-worker binary is invalid");
    let record_root = root.join(".tmp/test-infra").join(session.run_id());
    std::fs::create_dir_all(&record_root).expect("create run-scoped source record root");

    let output = Command::new(root.join("scripts/deploy/staging-worker-smoke.sh"))
        .arg("lease-recovery")
        .env("ORION_SERVER_BIN", &server)
        .env("ORION_STAGING_WORKER_BIN", &worker)
        .env("ORION_STAGING_RECORD_ROOT", record_root)
        .output()
        .expect("run staging-worker lease-recovery smoke");
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "staging-worker lease-recovery smoke failed: {text}"
    );
    for expected in [
        "staging-lease-source: sha256 verified and read back",
        "local staging lease: stop released dedicated advisory lock",
        "local staging lease: lock=reacquired session=fenced replay=active-only expired=not-replayed leases=2",
        "local staging lease: expired-worker=stale_lease no-partial-completion",
        "local staging lease: stale-worker=stale_lease no-partial-completion leases=2",
        "staging worker lease-recovery smoke ok",
    ] {
        assert!(text.contains(expected), "missing {expected}");
    }
    assert!(!text.contains("Bearer "));
    assert!(!text.contains(session.jwt_hmac_secret()));
}

#[test]
#[ignore = "requires test infrastructure"]
fn prd16_dependency_faults_recover_and_lock_loss_stops_without_forged_output() {
    let _guard = SMOKE_LOCK.lock().expect("staging smoke lock");
    let session = InfraSession::from_env().expect("test infra");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root");
    let server = PathBuf::from(std::env::var("ORION_SERVER_BIN").expect("explicit server binary"));
    let worker = PathBuf::from(env!("CARGO_BIN_EXE_staging-worker"));
    assert!(executable(&server), "explicit server binary is invalid");
    assert!(executable(&worker), "own staging-worker binary is invalid");
    let record_root = root.join(".tmp/test-infra").join(session.run_id());
    std::fs::create_dir_all(&record_root).expect("create run-scoped source record root");

    let output = Command::new(root.join("scripts/deploy/staging-worker-smoke.sh"))
        .arg("dependency-failure")
        .env("ORION_SERVER_BIN", &server)
        .env("ORION_STAGING_WORKER_BIN", &worker)
        .env("ORION_STAGING_RECORD_ROOT", record_root)
        .output()
        .expect("run staging-worker dependency-failure smoke");
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "staging-worker dependency-failure smoke failed: {text}"
    );
    for expected in [
        "staging-recovery-source: sha256 verified and read back",
        "local staging recovery: database=503 recovered=ready no-forged-output",
        "local staging recovery: object_store=503 recovered=ready no-forged-output",
        "local staging recovery: lock-loss=bounded-nonzero listener=closed no-forged-output",
        "staging worker dependency-failure smoke ok",
    ] {
        assert!(text.contains(expected), "missing {expected}");
    }
    assert!(!text.contains("orion2 staging protocol output"));
    assert!(!text.contains("192.168.1.30"));
    assert!(!text.contains("Bearer "));
    assert!(!text.contains(session.jwt_hmac_secret()));
}

#[test]
#[ignore = "requires test infrastructure"]
fn prd48_direct_start_failure_hides_server_log() {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

    let _guard = SMOKE_LOCK.lock().expect("staging smoke lock");
    let session = InfraSession::from_env().expect("test infra");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root");
    let worker = PathBuf::from(env!("CARGO_BIN_EXE_staging-worker"));
    assert!(executable(&worker), "own staging-worker binary is invalid");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock")
        .as_nanos();
    let directory = std::env::temp_dir().join(format!(
        "orion2-prd48-startup-{}-{}-{nonce}",
        session.run_id(),
        std::process::id()
    ));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .expect("create startup failure fixture");
    let scratch = ScratchDir(directory);
    let server = scratch.0.join("server");
    let mut fake = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .open(&server)
        .expect("create fake server");
    fake.write_all(b"#!/bin/sh\nprintf '%s\\n' 'UNTRUSTED_SERVER_STARTUP_SENTINEL'\nexit 1\n")
        .expect("write fake server");
    drop(fake);

    // Recovery has its own run-scoped role and database, and shares the initial
    // server startup path with reconnect. Invoke the smoke directly, not through
    // the Rust reconnect output filter.
    let output = Command::new(root.join("scripts/deploy/staging-worker-smoke.sh"))
        .arg("recovery")
        .env("ORION_SERVER_BIN", &server)
        .env("ORION_STAGING_WORKER_BIN", &worker)
        .output()
        .expect("run startup failure smoke");
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.status.code(), Some(1), "unexpected smoke exit");
    assert!(
        text.lines()
            .any(|line| line == "staging server did not become ready"),
        "missing startup failure; fixed causes: {:?}",
        safe_smoke_failures(&text)
    );
    assert!(
        !text.contains("UNTRUSTED_SERVER_STARTUP_SENTINEL"),
        "raw server startup output was forwarded"
    );
    let scratch_path = scratch.0.clone();
    drop(scratch);
    assert!(!scratch_path.exists(), "startup fixture was not removed");
}

#[test]
#[ignore = "requires test infrastructure"]
fn prd48_business_heartbeat_and_bounded_reconnect() {
    let guard = SMOKE_LOCK.lock().expect("staging smoke lock");
    let session = InfraSession::from_env().expect("test infra");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root");
    let server = PathBuf::from(std::env::var("ORION_SERVER_BIN").expect("explicit server binary"));
    let worker = PathBuf::from(env!("CARGO_BIN_EXE_staging-worker"));
    assert!(executable(&server), "explicit server binary is invalid");
    assert!(executable(&worker), "own staging-worker binary is invalid");
    let outage = ProxyOutage::new(&root, session.run_id());

    let output = Command::new(root.join("scripts/deploy/staging-worker-smoke.sh"))
        .arg("reconnect")
        .env("ORION_SERVER_BIN", &server)
        .env("ORION_STAGING_WORKER_BIN", &worker)
        .env("PATH", &outage.path)
        .env("ORION_PRD48_DOCKER", &outage.docker)
        .env("ORION_PRD48_LOG", &outage.log)
        .env("ORION_PRD48_MARKER", &outage.marker)
        .output()
        .expect("run staging-worker reconnect smoke");
    // The smoke has exited and cleaned up its shared ports. Keep a failed
    // assertion from poisoning the lock for the independent smoke tests.
    drop(guard);
    let timings = std::fs::read_to_string(outage.marker.with_extension("timing"))
        .unwrap_or_default()
        .split_ascii_whitespace()
        .take(8)
        .filter_map(|value| value.parse::<u64>().ok())
        .collect::<Vec<_>>();
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    let diagnostics = reconnect_diagnostics(&text);
    let causes = safe_smoke_failures(&text);
    assert!(
        output.status.success(),
        "staging-worker reconnect smoke failed; exit: {:?}; causes: {causes:?}; retry diagnostics: {diagnostics:?}; stop/start samples (monotonic ms, failed attempts): {timings:?}",
        output.status.code()
    );
    assert_eq!(
        std::fs::read_to_string(&outage.marker).expect("outage fixture marker"),
        "observed\noutage-complete\nstartup-delayed\nstarted\n",
        "the controlled outage did not observe a retry and restart the proxy"
    );
    assert!(
        !diagnostics.is_empty() && diagnostics.len() <= 5,
        "controlled outage must produce bounded retry diagnostics"
    );
    for expected in [
        "staging worker heartbeat ping=unchanged",
        "staging worker heartbeat renewal=extended",
        "staging worker reconnect lease=unique",
        "staging worker reconnect smoke ok",
    ] {
        assert!(text.contains(expected), "missing {expected}");
    }
    assert!(!text.contains("orion2 staging protocol output"));
    assert!(!text.contains("192.168.1.30"));
    assert!(!text.contains("Bearer "));
    assert!(!text.contains(session.jwt_hmac_secret()));
    assert!(!text.contains("UNTRUSTED_DIAGNOSTIC_SENTINEL"));
    let scratch_path = outage._scratch.0.clone();
    drop(outage);
    assert!(!scratch_path.exists(), "proxy fixture was not removed");
}
