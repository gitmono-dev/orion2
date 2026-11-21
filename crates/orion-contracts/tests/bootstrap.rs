use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use orion_contracts::{
    ErrorEnvelope, ORION_V1_NAMESPACE, ORION_V1_SCHEMA_VERSION, SchemaVersion, schema_version,
    validate_schema_version,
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

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

#[test]
fn schema_version_is_orion_v1() {
    let version = schema_version();
    assert_eq!(version.namespace, ORION_V1_NAMESPACE);
    assert_eq!(version.version, ORION_V1_SCHEMA_VERSION);
    validate_schema_version(&version).expect("frozen schema must validate");
}

#[test]
fn schema_version_rejects_unknown_namespace_and_version() {
    let unknown = SchemaVersion {
        namespace: "mega.v2".to_owned(),
        version: ORION_V1_SCHEMA_VERSION,
    };
    let unknown_error = validate_schema_version(&unknown).expect_err("mega namespace");
    assert_eq!(unknown_error.code(), ErrorEnvelope::INVALID_NAMESPACE);

    let wrong_version = SchemaVersion {
        namespace: ORION_V1_NAMESPACE.to_owned(),
        version: 99,
    };
    let version_error = validate_schema_version(&wrong_version).expect_err("other version");
    assert_eq!(version_error.code(), ErrorEnvelope::INVALID_SCHEMA_VERSION);
}

#[test]
fn error_envelope_json_roundtrip_has_no_secret_fields() {
    let envelope = ErrorEnvelope::invalid_namespace("other");
    let json = serde_json::to_value(&envelope).expect("serialize envelope");
    let object = json.as_object().expect("object");
    assert!(object.contains_key("namespace"));
    assert!(object.contains_key("version"));
    assert!(object.contains_key("error"));
    assert!(!object.contains_key("token"));
    assert!(!object.contains_key("secret"));
    assert!(!object.contains_key("key"));
    let decoded: ErrorEnvelope = serde_json::from_value(json).expect("deserialize envelope");
    assert_eq!(decoded, envelope);
    envelope.validate().expect("example envelope validates");
}

#[test]
fn cargo_metadata_lists_workspace_packages() {
    let root = workspace_root();
    let output = Command::new("cargo")
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(&root)
        .output()
        .expect("cargo metadata");
    assert!(
        output.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("metadata json");
    let packages = metadata["packages"].as_array().expect("packages");
    let mut names: Vec<&str> = packages
        .iter()
        .map(|package| package["name"].as_str().expect("package name"))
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
    assert_workspace_server_dependencies(&read(&root.join("Cargo.toml")));
}

fn assert_workspace_server_dependencies(text: &str) {
    assert!(
        text.contains("axum ="),
        "workspace.dependencies must contain axum"
    );
    assert!(
        text.contains("jsonwebtoken ="),
        "workspace.dependencies must contain jsonwebtoken"
    );
    let Some(tokio) = text.split("tokio =").nth(1) else {
        panic!("workspace.dependencies must contain tokio");
    };
    let Some(features) = tokio.split("features = [").nth(1) else {
        panic!("tokio dependency must list features");
    };
    let block = features.split(']').next().expect("tokio feature list");
    assert!(
        block.contains("\"net\""),
        "tokio features must contain net: {block}"
    );
}

#[test]
fn manifests_have_no_mega_postgres_qlean_or_credentials() {
    let root = workspace_root();
    let files = [
        root.join("Cargo.toml"),
        root.join("crates/orion-contracts/Cargo.toml"),
        root.join("Cargo.lock"),
    ];
    for path in files {
        let text = read(&path).to_lowercase();
        assert!(
            !text.contains("/mega/") && !text.contains("path = \"/run/media/genedna/data/mega"),
            "{} must not depend on Mega paths",
            path.display()
        );
        assert!(
            !text.contains("qlean"),
            "{} must not mention qlean",
            path.display()
        );
        assert!(
            !text.contains("aws_secret")
                && !text.contains("private_key")
                && !text.contains("begin rsa"),
            "{} must not contain production credentials",
            path.display()
        );
    }
    let contracts_manifest = read(&root.join("crates/orion-contracts/Cargo.toml")).to_lowercase();
    assert!(
        !contracts_manifest.contains("postgres")
            && !contracts_manifest.contains("sqlx")
            && !contracts_manifest.contains("tokio-postgres"),
        "orion-contracts must not pull PostgreSQL"
    );
}

#[test]
fn rust_toolchain_pin_matches_running_compiler() {
    let root = workspace_root();
    let toolchain = read(&root.join("rust-toolchain.toml"));
    assert!(toolchain.contains("channel = \"1.98.0\""));
    let output = Command::new("rustc")
        .args(["--version"])
        .current_dir(&root)
        .output()
        .expect("rustc --version");
    assert!(output.status.success());
    let version = String::from_utf8_lossy(&output.stdout);
    assert!(
        version.contains("1.98.0"),
        "expected rustc 1.98.0, got {version}"
    );
}

fn write_ignore_pair(root: &Path, git_body: &str, libra_body: &str) {
    fs::write(root.join(".gitignore"), git_body).expect("write .gitignore");
    fs::write(root.join(".libraignore"), libra_body).expect("write .libraignore");
}

fn run_ignore_sync(root: &Path) -> std::process::Output {
    let script = workspace_root().join("scripts/check-ignore-sync.py");
    Command::new("python3")
        .args([script.as_os_str(), "--root".as_ref(), root.as_os_str()])
        .output()
        .expect("python3 scripts/check-ignore-sync.py")
}

#[test]
fn ignore_sync_passes_on_repository_files() {
    let output = run_ignore_sync(&workspace_root());
    assert!(
        output.status.success(),
        "ignore sync failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn ignore_sync_fails_when_one_side_adds_a_rule() {
    let tmp = tempfile_dir("one-side");
    write_ignore_pair(&tmp, "target/\n.env.test\n", "target/\n");
    let output = run_ignore_sync(&tmp);
    assert!(!output.status.success(), "one-sided extra rule must fail");
}

#[test]
fn ignore_sync_fails_when_order_or_exception_differs() {
    let tmp = tempfile_dir("order");
    write_ignore_pair(&tmp, "target/\n.env.test\n", ".env.test\ntarget/\n");
    let order = run_ignore_sync(&tmp);
    assert!(!order.status.success(), "reordered rules must fail");

    let tmp = tempfile_dir("exception");
    write_ignore_pair(&tmp, "artifacts/\n!docs/plan/evidence/\n", "artifacts/\n");
    let exception = run_ignore_sync(&tmp);
    assert!(!exception.status.success(), "missing ! exception must fail");
}

#[test]
fn ignore_sync_fails_when_a_file_is_missing() {
    let tmp = tempfile_dir("missing");
    fs::write(tmp.join(".gitignore"), "target/\n").expect("write .gitignore");
    let output = run_ignore_sync(&tmp);
    assert_eq!(output.status.code(), Some(2));
}

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for TempDir {
    type Target = Path;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

fn tempfile_dir(name: &str) -> TempDir {
    let dir = std::env::temp_dir().join(format!(
        "orion-contracts-bootstrap-{}-{}",
        name,
        std::process::id()
    ));
    if dir.exists() {
        fs::remove_dir_all(&dir).expect("clean temp dir");
    }
    fs::create_dir_all(&dir).expect("create temp dir");
    TempDir(dir)
}
