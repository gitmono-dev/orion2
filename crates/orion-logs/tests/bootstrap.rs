use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use orion_logs::{
    HUB_CAPACITY, LOG_READ_LIMIT_DEFAULT, LOG_READ_LIMIT_MAX, LOG_READ_LIMIT_MIN, MAX_CHUNK_BYTES,
    MAX_CHUNKS_PER_ATTEMPT, MemoryObjectStore, ObjectStore, PUT_TIMEOUT_MS, PutOutcome,
    RETRY_BACKOFF_MS, RETRY_MAX,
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

#[test]
fn constants_match_plan() {
    assert_eq!(MAX_CHUNK_BYTES, 65536);
    assert_eq!(MAX_CHUNKS_PER_ATTEMPT, 10000);
    assert_eq!(LOG_READ_LIMIT_DEFAULT, 50);
    assert_eq!(LOG_READ_LIMIT_MIN, 1);
    assert_eq!(LOG_READ_LIMIT_MAX, 100);
    assert_eq!(HUB_CAPACITY, 256);
    assert_eq!(PUT_TIMEOUT_MS, 5000);
    assert_eq!(RETRY_MAX, 3);
    assert_eq!(RETRY_BACKOFF_MS, [50, 100, 200]);
}

#[tokio::test]
async fn memory_put_if_absent_created_then_exists_keeps_original_body() {
    let store = MemoryObjectStore::new();
    let created = store
        .put_if_absent("environment/env/build/att/log/1.json", b"first")
        .await
        .expect("create");
    assert_eq!(created, PutOutcome::Created);
    let exists = store
        .put_if_absent("environment/env/build/att/log/1.json", b"second")
        .await
        .expect("exists");
    assert_eq!(exists, PutOutcome::Exists);
    let body = store
        .get("environment/env/build/att/log/1.json")
        .await
        .expect("get");
    assert_eq!(body, b"first");
}

#[tokio::test]
async fn memory_get_missing_is_not_found_and_delete_is_idempotent() {
    let store = MemoryObjectStore::new();
    let err = store.get("missing").await.expect_err("missing");
    assert_eq!(err.code(), orion_contracts::ErrorEnvelope::NOT_FOUND);
    store.delete("missing").await.expect("delete missing");
    store.put_if_absent("k", b"v").await.expect("create");
    store.delete("k").await.expect("delete");
    let gone = store.get("k").await.expect_err("deleted");
    assert_eq!(gone.code(), orion_contracts::ErrorEnvelope::NOT_FOUND);
}

#[test]
fn source_has_no_unwrap_expect_panic_or_local_log_files() {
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
            !text.contains("std::fs::write"),
            "{} must not write log content to the filesystem",
            path.display()
        );
        for needle in [".unwrap()", ".expect(", "panic!("] {
            assert!(
                !text.contains(needle),
                "{} must not use {} on production paths",
                path.display(),
                needle
            );
        }
    }
}

#[test]
fn cargo_metadata_lists_orion_logs_without_mega() {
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
    let mut names: Vec<&str> = metadata["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .map(|package| package["name"].as_str().expect("name"))
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        vec![
            "orion-contracts",
            "orion-db",
            "orion-logs",
            "orion-server",
            "orion-test-support",
            "orion-worker",
        ]
    );
    let workspace = fs::read_to_string(root.join("Cargo.toml")).expect("workspace Cargo.toml");
    assert!(workspace.contains("axum ="));
    assert!(workspace.contains("jsonwebtoken ="));
    let tokio = workspace
        .split("tokio =")
        .nth(1)
        .expect("tokio workspace dependency");
    let features = tokio.split("features = [").nth(1).expect("tokio features");
    let block = features.split(']').next().expect("feature list");
    assert!(block.contains("\"net\""));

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
    assert!(text.contains("aws-sdk-s3"), "PT03-08 must add aws-sdk-s3");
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
