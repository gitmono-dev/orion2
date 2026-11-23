use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use orion_worker::{
    BOOT_EPOCH_FILE, BOOT_EPOCH_LOCK_FILE, DIRTY_WORKSPACES_FILE, SpaceProbe,
    WORKER_INSTANCE_LOCK_FILE, WORKER_RECOVERY_LOCK_FILE, WorkspaceBackend, WorkspaceError,
    WorkspaceManager, validate_attempt_iso,
};

struct FixedSpaceProbe {
    available_bytes: u64,
}

impl SpaceProbe for FixedSpaceProbe {
    fn available_bytes(&self, _path: &Path) -> Result<u64, WorkspaceError> {
        Ok(self.available_bytes)
    }
}

fn new_manager(
    root: &Path,
    backend: WorkspaceBackend,
    available_bytes: u64,
    min_free_bytes: u64,
    max_cache_bytes: u64,
) -> WorkspaceManager {
    WorkspaceManager::new(root.join("work"), root.join("cache"), backend)
        .expect("workspace manager")
        .with_min_free_space_bytes(min_free_bytes)
        .with_max_cache_bytes(max_cache_bytes)
        .with_space_probe(Arc::new(FixedSpaceProbe { available_bytes }))
}

#[test]
fn startup_cleanup_orphans_with_agent_confirmed_clears_attempts_and_preserves_control_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mgr = new_manager(
        dir.path(),
        WorkspaceBackend::ScorpioFs,
        1024 * 1024 * 1024,
        1024,
        1024 * 1024,
    );

    // Seed orphan attempt + auth dirs and all control files.
    fs::create_dir_all(mgr.attempts_root().join("att_orphan_1/src")).expect("orphan attempt");
    fs::write(mgr.attempts_root().join("att_orphan_1/src/file.txt"), b"x").expect("orphan file");
    fs::create_dir_all(mgr.auth_root().join("att_orphan_1")).expect("orphan auth");
    fs::write(mgr.auth_root().join("att_orphan_1/token"), b"secret").expect("orphan token");
    fs::write(mgr.auth_root().join(BOOT_EPOCH_FILE), b"7\n").expect("boot epoch");
    fs::write(mgr.auth_root().join(BOOT_EPOCH_LOCK_FILE), b"").expect("boot epoch lock");

    let _instance_lock = mgr.acquire_instance_lock().expect("acquire instance lock");

    let report = mgr
        .cleanup_orphans(true)
        .expect("confirmed cleanup_orphans must succeed");
    assert_eq!(report.removed_attempts, vec!["att_orphan_1"]);
    assert_eq!(report.removed_auth_entries, vec!["att_orphan_1"]);
    assert!(!mgr.is_degraded());

    // Orphan dirs removed; all control files preserved intact.
    assert!(!mgr.attempts_root().join("att_orphan_1").exists());
    assert!(!mgr.auth_root().join("att_orphan_1").exists());
    assert_eq!(
        fs::read_to_string(mgr.auth_root().join(BOOT_EPOCH_FILE)).expect("read boot_epoch"),
        "7\n"
    );
    assert!(mgr.auth_root().join(BOOT_EPOCH_LOCK_FILE).exists());
    assert!(mgr.auth_root().join(WORKER_INSTANCE_LOCK_FILE).exists());
    assert!(mgr.auth_root().join(WORKER_RECOVERY_LOCK_FILE).exists());
}

#[test]
fn startup_cleanup_orphans_unconfirmed_preserves_attempts_persists_dirty_and_degrades() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mgr = new_manager(
        dir.path(),
        WorkspaceBackend::Libra,
        1024 * 1024 * 1024,
        1024,
        1024 * 1024,
    );
    fs::create_dir_all(mgr.attempts_root().join("att_live_1/src")).expect("seed attempt");
    fs::write(mgr.attempts_root().join("att_live_1/src/keep.txt"), b"keep").expect("keep");

    let err = mgr
        .cleanup_orphans(false)
        .expect_err("unconfirmed startup must fail closed");
    assert!(matches!(err, WorkspaceError::Degraded { .. }));
    assert!(mgr.is_degraded());

    // Shared /attempts MUST be preserved untouched!
    assert!(mgr.attempts_root().join("att_live_1/src/keep.txt").exists());
    let record = mgr
        .read_dirty_record()
        .expect("read dirty")
        .expect("dirty record persisted");
    assert_eq!(record.entries.len(), 1);
    assert_eq!(record.entries[0].attempt_id, "att_live_1");
    assert_eq!(record.entries[0].backend, "libra");

    // Degraded manager MUST reject new attempts.
    let prep_err = mgr
        .prepare_attempt("att_next_2")
        .expect_err("degraded manager must reject prepare_attempt");
    assert!(matches!(prep_err, WorkspaceError::Degraded { .. }));
}

#[test]
fn restart_with_existing_dirty_record_stays_degraded_and_preserves_attempts() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mgr1 = new_manager(
        dir.path(),
        WorkspaceBackend::ScorpioFs,
        1024 * 1024 * 1024,
        1024,
        1024 * 1024,
    );
    let ws = mgr1.prepare_attempt("att_dirty_1").expect("prepare");
    fs::write(ws.src_dir.join("artifact.txt"), b"evidence").expect("write");
    let err = mgr1
        .cleanup_attempt_with_reason("att_dirty_1", false, "UnconfirmedStop")
        .expect_err("unconfirmed cleanup must degrade");
    assert!(matches!(err, WorkspaceError::Degraded { .. }));

    // Simulate worker restart with a fresh WorkspaceManager instance even if agent_confirmed=true!
    let mgr2 = new_manager(
        dir.path(),
        WorkspaceBackend::ScorpioFs,
        1024 * 1024 * 1024,
        1024,
        1024 * 1024,
    );
    let restart_err = mgr2
        .cleanup_orphans(true)
        .expect_err("restart with dirty record must stay degraded");
    assert!(matches!(restart_err, WorkspaceError::Degraded { .. }));
    assert!(mgr2.is_degraded());
    assert!(ws.src_dir.join("artifact.txt").exists());
}

#[test]
fn restart_with_corrupt_or_missing_field_dirty_json_stays_degraded_and_preserves_attempts() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mgr = new_manager(
        dir.path(),
        WorkspaceBackend::ScorpioFs,
        1024 * 1024 * 1024,
        1024,
        1024 * 1024,
    );
    fs::create_dir_all(mgr.attempts_root().join("att_preserve/src")).expect("attempt");
    fs::create_dir_all(mgr.auth_root()).expect("auth");
    fs::write(
        mgr.auth_root().join(DIRTY_WORKSPACES_FILE),
        r#"{"schema_version": 1, "entries": [{"attempt_id": "att_preserve"}]}"#,
    )
    .expect("corrupt json");

    let err = mgr
        .cleanup_orphans(true)
        .expect_err("corrupt dirty JSON must degrade");
    assert!(matches!(err, WorkspaceError::CorruptDirtyState { .. }));
    assert!(mgr.is_degraded());
    assert!(mgr.attempts_root().join("att_preserve/src").exists());
    assert!(mgr.dirty_workspaces_path().exists());
}

#[test]
fn cleanup_attempt_unconfirmed_persists_dirty_preserves_workspace_and_degrades() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mgr = new_manager(
        dir.path(),
        WorkspaceBackend::ScorpioFs,
        1024 * 1024 * 1024,
        1024,
        1024 * 1024,
    );
    let ws = mgr.prepare_attempt("att_fail_clean").expect("prepare");
    fs::write(ws.src_dir.join("state.bin"), b"1234").expect("write");

    let err = mgr
        .cleanup_attempt("att_fail_clean", false)
        .expect_err("false confirmation must fail closed");
    assert!(matches!(err, WorkspaceError::Degraded { .. }));
    assert!(mgr.is_degraded());
    assert!(ws.src_dir.join("state.bin").exists());

    let record = mgr
        .read_dirty_record()
        .expect("read")
        .expect("must have dirty record");
    assert_eq!(record.entries[0].attempt_id, "att_fail_clean");
    assert_eq!(record.entries[0].backend, "scorpiofs");
}

#[test]
fn cleanup_attempt_confirmed_deletes_attempt_and_auth_dirs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mgr = new_manager(
        dir.path(),
        WorkspaceBackend::Libra,
        1024 * 1024 * 1024,
        1024,
        1024 * 1024,
    );
    let ws = mgr.prepare_attempt("att_clean_ok").expect("prepare");
    fs::write(ws.src_dir.join("main.rs"), b"fn main() {}").expect("write src");
    fs::write(ws.auth_dir.join("cred"), b"secret").expect("write auth");

    mgr.cleanup_attempt("att_clean_ok", true)
        .expect("confirmed cleanup must succeed");
    assert!(!mgr.is_degraded());
    assert!(!ws.attempt_dir.exists());
    assert!(!ws.auth_dir.exists());
    assert!(mgr.read_dirty_record().expect("read").is_none());
}

#[test]
fn cleanup_attempt_delete_failure_persists_dirty_and_degrades() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mgr = new_manager(
        dir.path(),
        WorkspaceBackend::Libra,
        1024 * 1024 * 1024,
        1024,
        1024 * 1024,
    );
    let ws = mgr.prepare_attempt("att_ro_fail").expect("prepare");
    fs::write(ws.src_dir.join("locked.txt"), b"x").expect("write");

    // Make `attempt_dir` read-only (0o500) so removing `src/locked.txt` fails under non-root UID.
    fs::set_permissions(&ws.src_dir, fs::Permissions::from_mode(0o500)).expect("chmod 500 src");
    fs::set_permissions(&ws.attempt_dir, fs::Permissions::from_mode(0o500)).expect("chmod 500 dir");

    let res = mgr.cleanup_attempt("att_ro_fail", true);

    // Always restore permissions so tempdir cleanup succeeds even on assertion failure.
    let _ = fs::set_permissions(&ws.attempt_dir, fs::Permissions::from_mode(0o700));
    let _ = fs::set_permissions(&ws.src_dir, fs::Permissions::from_mode(0o700));

    // Skip assertion only if running as root (UID 0 bypasses DAC 0500).
    // SAFETY: `geteuid` has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        let err = res.expect_err("delete failure must persist dirty and degrade");
        assert!(matches!(err, WorkspaceError::Degraded { .. }));
        assert!(mgr.is_degraded());
        let record = mgr
            .read_dirty_record()
            .expect("read")
            .expect("dirty record must exist");
        assert_eq!(record.entries[0].attempt_id, "att_ro_fail");
    }
}

#[test]
fn verify_and_clear_dirty_state_rejects_when_worker_instance_lock_held_ewouldblock() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mgr = new_manager(
        dir.path(),
        WorkspaceBackend::ScorpioFs,
        1024 * 1024 * 1024,
        1024,
        1024 * 1024,
    );
    let _ws = mgr.prepare_attempt("att_online").expect("prepare");
    let _ = mgr.cleanup_attempt("att_online", false);
    fs::remove_dir_all(mgr.attempts_root().join("att_online")).expect("manually clear attempts");

    // Simulate live resident worker holding `.worker_instance.lock`.
    let instance_lock = mgr.acquire_instance_lock().expect("acquire instance lock");

    let err = mgr
        .verify_and_clear_dirty_state(true, true)
        .expect_err("must fail closed with EWOULDBLOCK while worker is online");
    assert!(matches!(err, WorkspaceError::WorkerInstanceActive { .. }));
    assert!(
        mgr.dirty_workspaces_path().exists(),
        "dirty marker must NOT be removed while resident worker is alive"
    );

    // Drop the resident worker lock: now recovery succeeds!
    drop(instance_lock);
    mgr.verify_and_clear_dirty_state(true, true)
        .expect("recovery must succeed once worker is offline and clean");
    assert!(!mgr.dirty_workspaces_path().exists());
    assert!(!mgr.is_degraded());
}

#[test]
fn verify_and_clear_dirty_state_enforces_all_preconditions_before_clearing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mgr = new_manager(
        dir.path(),
        WorkspaceBackend::ScorpioFs,
        1024 * 1024 * 1024,
        1024,
        1024 * 1024,
    );
    let ws = mgr.prepare_attempt("att_precond").expect("prepare");
    let _ = mgr.cleanup_attempt("att_precond", false);

    // 1. agent_reconcile_clean == false -> refused, marker preserved.
    let err1 = mgr
        .verify_and_clear_dirty_state(false, true)
        .expect_err("must reject when agent_reconcile_clean is false");
    assert!(matches!(
        err1,
        WorkspaceError::RecoveryPreconditionFailed { .. }
    ));
    assert!(mgr.dirty_workspaces_path().exists());

    // 2. scorpio_clean == false -> refused, marker preserved.
    let err2 = mgr
        .verify_and_clear_dirty_state(true, false)
        .expect_err("must reject when scorpio_clean is false");
    assert!(matches!(
        err2,
        WorkspaceError::RecoveryPreconditionFailed { .. }
    ));
    assert!(mgr.dirty_workspaces_path().exists());

    // 3. /attempts still non-empty -> refused, marker preserved.
    let err3 = mgr
        .verify_and_clear_dirty_state(true, true)
        .expect_err("must reject when /attempts is non-empty");
    assert!(matches!(
        err3,
        WorkspaceError::RecoveryPreconditionFailed { .. }
    ));
    assert!(mgr.dirty_workspaces_path().exists());

    // 4. Corrupt dirty JSON even with empty /attempts -> refused, marker preserved.
    fs::remove_dir_all(&ws.attempt_dir).expect("remove attempt dir");
    let saved_valid = fs::read(mgr.dirty_workspaces_path()).expect("save valid marker");
    fs::write(mgr.dirty_workspaces_path(), b"{corrupt").expect("corrupt marker");
    let err4 = mgr
        .verify_and_clear_dirty_state(true, true)
        .expect_err("must reject corrupt dirty JSON");
    assert!(matches!(err4, WorkspaceError::CorruptDirtyState { .. }));
    assert!(mgr.dirty_workspaces_path().exists());

    // 5. Restore valid marker with empty /attempts + agent clean + scorpio clean -> succeeds!
    fs::write(mgr.dirty_workspaces_path(), saved_valid).expect("restore valid marker");
    mgr.verify_and_clear_dirty_state(true, true)
        .expect("must clear dirty marker once all checks pass");
    assert!(!mgr.dirty_workspaces_path().exists());
    assert!(!mgr.is_degraded());

    // 6. Calling verify_and_clear_dirty_state when marker is missing must fail closed!
    let err6 = mgr
        .verify_and_clear_dirty_state(true, true)
        .expect_err("missing dirty marker must be rejected");
    assert!(matches!(
        err6,
        WorkspaceError::RecoveryPreconditionFailed { .. }
    ));
}

#[test]
fn unconfirmed_cleanup_with_corrupt_existing_marker_still_degrades_and_rejects_attempts() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mgr = new_manager(
        dir.path(),
        WorkspaceBackend::ScorpioFs,
        1024 * 1024 * 1024,
        1024,
        1024 * 1024,
    );
    let _ws = mgr.prepare_attempt("att_corrupt_case").expect("prepare");
    fs::write(mgr.dirty_workspaces_path(), b"{corrupt-existing").expect("corrupt marker");

    let err = mgr
        .cleanup_attempt("att_corrupt_case", false)
        .expect_err("unconfirmed cleanup with corrupt marker must degrade");
    assert!(matches!(err, WorkspaceError::Degraded { .. }));
    assert!(mgr.is_degraded());
    assert!(
        mgr.prepare_attempt("att_should_reject").is_err(),
        "manager must NOT fail open after marker persistence failure"
    );
}

#[test]
fn prepare_attempt_rejects_src_and_auth_symlinks_pointing_outside_workspace() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().expect("tempdir");
    let outside = dir.path().join("outside");
    fs::create_dir_all(&outside).expect("outside dir");
    let mgr = new_manager(
        dir.path(),
        WorkspaceBackend::Libra,
        1024 * 1024 * 1024,
        1024,
        1024 * 1024,
    );
    fs::create_dir_all(mgr.attempts_root().join("att_symlink_src")).expect("attempt dir");
    symlink(&outside, mgr.attempts_root().join("att_symlink_src/src")).expect("symlink src");

    let err = mgr
        .prepare_attempt("att_symlink_src")
        .expect_err("src symlink escape must be rejected");
    assert!(matches!(err, WorkspaceError::InvalidPath { .. }));

    // Symlinked auth root must also be rejected before chmod/use.
    let dir2 = tempfile::tempdir().expect("tempdir2");
    let outside2 = dir2.path().join("outside2");
    fs::create_dir_all(&outside2).expect("outside2");
    let mgr2 = new_manager(
        dir2.path(),
        WorkspaceBackend::Libra,
        1024 * 1024 * 1024,
        1024,
        1024 * 1024,
    );
    fs::create_dir_all(mgr2.work_root()).expect("work root");
    symlink(&outside2, mgr2.auth_root()).expect("symlink auth root");
    let err2 = mgr2
        .prepare_attempt("att_symlink_auth")
        .expect_err("auth symlink escape must be rejected");
    assert!(matches!(err2, WorkspaceError::InvalidPath { .. }));
}

#[test]
fn confirmed_cleanup_degrades_on_planted_symlink_path_error() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().expect("tempdir");
    let outside = dir.path().join("outside");
    fs::create_dir_all(&outside).expect("outside");
    let mgr = new_manager(
        dir.path(),
        WorkspaceBackend::Libra,
        1024 * 1024 * 1024,
        1024,
        1024 * 1024,
    );
    fs::create_dir_all(mgr.attempts_root()).expect("attempts");
    symlink(&outside, mgr.attempts_root().join("att_planted_link")).expect("symlink");

    let err = mgr
        .cleanup_attempt("att_planted_link", true)
        .expect_err("planted symlink in confirmed cleanup must degrade");
    assert!(matches!(err, WorkspaceError::Degraded { .. }));
    assert!(mgr.is_degraded());
    assert!(mgr.read_dirty_record().expect("read").is_some());

    // Base directory symlink failure during both cleanup_orphans(false) and cleanup_attempt(_, true)
    // must ALSO transition to Degraded (never fail open).
    let dir2 = tempfile::tempdir().expect("tempdir2");
    let outside2 = dir2.path().join("outside2");
    fs::create_dir_all(&outside2).expect("outside2");
    let mgr2 = new_manager(
        dir2.path(),
        WorkspaceBackend::Libra,
        1024 * 1024 * 1024,
        1024,
        1024 * 1024,
    );
    fs::create_dir_all(mgr2.work_root()).expect("work root");
    symlink(&outside2, mgr2.attempts_root()).expect("symlink attempts_root");

    let err_startup = mgr2
        .cleanup_orphans(false)
        .expect_err("unconfirmed startup with base symlink must degrade");
    assert!(matches!(err_startup, WorkspaceError::Degraded { .. }));
    assert!(mgr2.is_degraded());
    assert!(mgr2.prepare_attempt("att_after_bad_startup").is_err());

    let mgr3 = new_manager(
        dir2.path(),
        WorkspaceBackend::Libra,
        1024 * 1024 * 1024,
        1024,
        1024 * 1024,
    );
    let err_confirmed = mgr3
        .cleanup_attempt("att_base_link", true)
        .expect_err("confirmed cleanup with base symlink must degrade");
    assert!(matches!(err_confirmed, WorkspaceError::Degraded { .. }));
    assert!(mgr3.is_degraded());
    assert!(mgr3.prepare_attempt("att_after_bad_cleanup").is_err());

    // Recovery-lock open failure (e.g., directory at `.worker_recovery.lock` -> EISDIR) must
    // ALSO transition to Degraded on both `cleanup_orphans(false)` and `cleanup_attempt(_, true)`.
    let dir3 = tempfile::tempdir().expect("tempdir3");
    let mgr4 = new_manager(
        dir3.path(),
        WorkspaceBackend::Libra,
        1024 * 1024 * 1024,
        1024,
        1024 * 1024,
    );
    fs::create_dir_all(mgr4.recovery_lock_path()).expect("plant directory at recovery lock path");

    let err_lock_startup = mgr4
        .cleanup_orphans(false)
        .expect_err("recovery lock failure on unconfirmed startup must degrade");
    assert!(matches!(err_lock_startup, WorkspaceError::Degraded { .. }));
    assert!(mgr4.is_degraded());
    assert!(mgr4.prepare_attempt("att_after_lock_startup").is_err());

    let mgr5 = new_manager(
        dir3.path(),
        WorkspaceBackend::Libra,
        1024 * 1024 * 1024,
        1024,
        1024 * 1024,
    );
    let err_lock_cleanup = mgr5
        .cleanup_attempt("att_lock_fail", true)
        .expect_err("recovery lock failure on confirmed cleanup must degrade");
    assert!(matches!(err_lock_cleanup, WorkspaceError::Degraded { .. }));
    assert!(mgr5.is_degraded());
    assert!(mgr5.prepare_attempt("att_after_lock_cleanup").is_err());
}

#[test]
fn prepare_attempt_rejects_path_escape_and_generates_valid_attempt_iso() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mgr = new_manager(
        dir.path(),
        WorkspaceBackend::ScorpioFs,
        1024 * 1024 * 1024,
        1024,
        1024 * 1024,
    );

    for bad in ["../escape", "a/b", "..", ".boot_epoch", "att/../x"] {
        let err = mgr
            .prepare_attempt(bad)
            .expect_err("path escape must be rejected");
        assert!(matches!(err, WorkspaceError::InvalidPath { .. }));
    }

    let ws = mgr
        .prepare_attempt("att_0196f3a8_ok")
        .expect("valid attempt");
    assert!(ws.src_dir.is_dir());
    assert!(ws.auth_dir.is_dir());
    assert_eq!(ws.attempt_dir.parent(), Some(mgr.attempts_root().as_path()));
    assert_eq!(ws.auth_dir.parent(), Some(mgr.auth_root().as_path()));
    assert!(validate_attempt_iso(&ws.attempt_iso).is_ok());
    // Private auth dir must be 0700.
    let mode = fs::metadata(&ws.auth_dir)
        .expect("auth meta")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o700);
}

#[test]
fn prepare_attempt_fails_closed_when_space_probe_below_minimum() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mgr = new_manager(
        dir.path(),
        WorkspaceBackend::ScorpioFs,
        512,
        1024,
        1024 * 1024,
    );

    let err = mgr
        .prepare_attempt("att_low_disk")
        .expect_err("insufficient space must fail closed");
    assert!(matches!(
        err,
        WorkspaceError::InsufficientSpace {
            available_bytes: 512,
            required_bytes: 1024,
            ..
        }
    ));
    assert!(!mgr.attempts_root().join("att_low_disk").exists());
}

#[test]
fn cache_lru_eviction_removes_oldest_entries_until_within_budget() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mgr = new_manager(
        dir.path(),
        WorkspaceBackend::ScorpioFs,
        1024 * 1024 * 1024,
        1024,
        250,
    );
    fs::create_dir_all(mgr.cache_root()).expect("cache dir");

    let now = SystemTime::now();
    let write_with_age = |name: &str, size: usize, age_secs: u64| {
        let path = mgr.cache_root().join(name);
        let file = fs::File::create(&path).expect("create cache entry");
        fs::write(&path, vec![b'a'; size]).expect("write cache entry");
        let ts = now - Duration::from_secs(age_secs);
        file.set_times(fs::FileTimes::new().set_accessed(ts).set_modified(ts))
            .expect("set atime and mtime");
    };

    write_with_age("entry_oldest", 100, 300);
    write_with_age("entry_middle", 100, 200);
    write_with_age("entry_newest", 100, 100);
    write_with_age("entry_fresh", 100, 10);

    // Touch `entry_oldest` as recently used: true LRU must keep it and evict `entry_middle` + `entry_newest`!
    mgr.touch_cache_entry("entry_oldest")
        .expect("touch_cache_entry must promote entry_oldest to MRU");

    let report = mgr
        .enforce_cache_budget()
        .expect("cache eviction must succeed");
    assert_eq!(report.bytes_before, 400);
    assert_eq!(report.bytes_after, 200);
    assert_eq!(
        report.evicted_entries,
        vec!["entry_middle".to_owned(), "entry_newest".to_owned()]
    );
    assert!(mgr.cache_root().join("entry_oldest").exists());
    assert!(!mgr.cache_root().join("entry_middle").exists());
    assert!(!mgr.cache_root().join("entry_newest").exists());
    assert!(mgr.cache_root().join("entry_fresh").exists());
}
