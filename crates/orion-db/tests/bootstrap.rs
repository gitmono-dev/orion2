use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::{TimeDelta, TimeZone, Utc};
use orion_contracts::ids::validate_id;
use orion_db::{
    Clock, EXPIRE_LEASES_LIMIT_DEFAULT, EXPIRE_LEASES_LIMIT_MAX, EXPIRE_LEASES_LIMIT_MIN,
    FrozenClock, ID_PREFIXES, IdGenerator, LEASE_TTL_SECS, MAX_ACTIVE_LEASES_PER_WORKER,
    MAX_TARGETS_PER_TASK, SeqIdGenerator,
};

fn workspace_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        let manifest = dir.join("Cargo.toml");
        if manifest.is_file() {
            let text = fs::read_to_string(&manifest).expect("workspace Cargo.toml");
            if text.lines().any(|line| line.trim() == "[workspace]") {
                return dir;
            }
        }
        if !dir.pop() {
            panic!(
                "workspace root not found from {}",
                env!("CARGO_MANIFEST_DIR")
            );
        }
    }
}

#[test]
fn seq_id_generator_increments_and_matches_validate_id() {
    let generator = SeqIdGenerator::new();
    let first = generator.next("task");
    let second = generator.next("task");
    validate_id("task_id", &first).expect("first id");
    validate_id("task_id", &second).expect("second id");
    assert_eq!(first, "task-00000000000000000000000000000000");
    assert_eq!(second, "task-00000000000000000000000000000001");
    assert_ne!(first, second);
    for prefix in ID_PREFIXES {
        let id = generator.next(prefix);
        validate_id("id", &id).expect("generated id");
        assert!(id.starts_with(&format!("{prefix}-")));
        let hex = id.rsplit_once('-').expect("prefix-hex").1;
        assert_eq!(hex.len(), 32);
        assert!(
            hex.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
    }
}

#[test]
fn frozen_clock_advances() {
    let start = Utc
        .with_ymd_and_hms(2026, 9, 13, 0, 0, 0)
        .single()
        .expect("fixed timestamp");
    let clock = FrozenClock::new(start);
    assert_eq!(clock.now(), start);
    clock.advance(TimeDelta::seconds(LEASE_TTL_SECS));
    assert_eq!(clock.now(), start + TimeDelta::seconds(LEASE_TTL_SECS));
}

#[test]
fn persistence_constants_match_plan() {
    assert_eq!(LEASE_TTL_SECS, 60);
    assert_eq!(MAX_ACTIVE_LEASES_PER_WORKER, 1);
    assert_eq!(MAX_TARGETS_PER_TASK, 256);
    assert_eq!(EXPIRE_LEASES_LIMIT_DEFAULT, 100);
    assert_eq!(EXPIRE_LEASES_LIMIT_MIN, 1);
    assert_eq!(EXPIRE_LEASES_LIMIT_MAX, 100);
}

#[test]
fn source_does_not_use_compile_time_query_macros() {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs(&src, &mut files);
    assert!(!files.is_empty());
    for path in files {
        let text = fs::read_to_string(&path).expect("read rust source");
        assert!(
            !text.contains("sqlx::query!"),
            "{} must not use sqlx compile-time query macros",
            path.display()
        );
        assert!(
            !text.contains("sqlx::query_as!"),
            "{} must not use sqlx compile-time query macros",
            path.display()
        );
        assert!(
            !text.contains("sqlx::query_scalar!"),
            "{} must not use sqlx compile-time query macros",
            path.display()
        );
    }
}

#[test]
#[should_panic(expected = "not in ID_PREFIXES")]
fn seq_id_generator_rejects_unknown_prefix() {
    let _ = SeqIdGenerator::new().next("other");
}

#[test]
#[should_panic(expected = "exhausted")]
fn seq_id_generator_fails_when_counter_exhausted() {
    let _ = SeqIdGenerator::with_next(u128::MAX).next("task");
}

#[test]
fn cargo_build_workspace_tests_without_database_url() {
    let root = workspace_root();
    let output = Command::new("env")
        .args([
            "-u",
            "DATABASE_URL",
            "cargo",
            "build",
            "--workspace",
            "--tests",
        ])
        .current_dir(&root)
        .env_remove("DATABASE_URL")
        .output()
        .expect("cargo build --workspace --tests");
    assert!(
        output.status.success(),
        "cargo build --workspace --tests failed without DATABASE_URL: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn cargo_metadata_lists_orion_db_without_mega() {
    let root = workspace_root();
    let no_deps = Command::new("cargo")
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(&root)
        .output()
        .expect("cargo metadata --no-deps");
    assert!(
        no_deps.status.success(),
        "{}",
        String::from_utf8_lossy(&no_deps.stderr)
    );
    let metadata: serde_json::Value =
        serde_json::from_slice(&no_deps.stdout).expect("metadata json");
    let names: Vec<&str> = metadata["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .map(|package| package["name"].as_str().expect("name"))
        .collect();
    assert!(names.contains(&"orion-db"));
    assert!(names.contains(&"orion-logs"));

    let with_deps = Command::new("cargo")
        .args(["metadata", "--format-version", "1"])
        .current_dir(&root)
        .output()
        .expect("cargo metadata");
    assert!(with_deps.status.success());
    let text = String::from_utf8_lossy(&with_deps.stdout);
    assert!(!text.contains("callisto"));
    assert!(!text.contains("sea-orm"));
    assert!(!text.contains("/mega/"));
}

fn collect_rs(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            collect_rs(&path, files);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            files.push(path);
        }
    }
}
