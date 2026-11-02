use std::path::{Path, PathBuf};
use std::process::Command;

use orion_test_support::InfraSession;

static SMOKE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
fn prd48_business_heartbeat_and_bounded_reconnect() {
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
        .arg("reconnect")
        .env("ORION_SERVER_BIN", &server)
        .env("ORION_STAGING_WORKER_BIN", &worker)
        .output()
        .expect("run staging-worker reconnect smoke");
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "staging-worker reconnect smoke failed: {text}"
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
}
