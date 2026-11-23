use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use mst2_codec::descriptor::ServingDescriptor;
use mst2_codec::metapage::{EntryKind, Page, page_id};
use orion_worker::{
    CanonicalErrorEnvelope, DEFAULT_FIXTURE_INSTANCE_ID, Mst2CapabilitiesResponse, Mst2Fixture,
    Mst2HealthResponse, Mst2ResolveResponse, derive_mst2_view_id,
};
use reqwest::StatusCode;
use serde_json::json;
use tempfile::TempDir;
use tokio::net::TcpListener;
use uuid::Uuid;

const TEST_COMMIT_SHA: &str = "0123456789abcdef0123456789abcdef01234567";

async fn spawn_fixture(fixture: Mst2Fixture) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let router = Arc::new(fixture).router();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://{addr}"), handle)
}

fn strict_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client")
}

#[test]
fn builds_canonical_metapages_serving_descriptor_and_derived_view_id() {
    let tmp = TempDir::new().expect("tempdir");
    fs::create_dir_all(tmp.path().join("smoke")).expect("mkdir smoke");
    fs::create_dir_all(tmp.path().join("empty_dir")).expect("mkdir empty");
    fs::write(tmp.path().join(".buckconfig"), "[cells]\nroot = .\n").expect("write buckconfig");
    let script_path = tmp.path().join("smoke/run.sh");
    fs::write(&script_path, "#!/bin/sh\necho ok\n").expect("write script");
    fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).expect("chmod 755");
    symlink("run.sh", tmp.path().join("smoke/run_link")).expect("symlink");

    let fixture = Mst2Fixture::from_directory(tmp.path(), TEST_COMMIT_SHA, "/project")
        .expect("build fixture");

    let expected_view_id = derive_mst2_view_id(TEST_COMMIT_SHA).expect("derive view_id");
    assert_eq!(fixture.view_id(), expected_view_id);
    assert_eq!(fixture.instance_id(), DEFAULT_FIXTURE_INSTANCE_ID);
    assert_eq!(fixture.scope(), "/project");

    // Verify canonical ServingDescriptor round-trip & snapshot_id derivation.
    let encoded_desc = fixture.descriptor().encode().expect("encode descriptor");
    let decoded_desc = ServingDescriptor::decode(&encoded_desc).expect("decode descriptor");
    assert_eq!(&decoded_desc, fixture.descriptor());
    let expected_sid = format!(
        "sha256:{}",
        hex::encode(decoded_desc.snapshot_id().expect("snapshot_id"))
    );
    assert_eq!(fixture.snapshot_id(), expected_sid);

    // Verify root & child MTP2 pages decode cleanly and preserve Regular/Executable/Symlink/Dir.
    let root_dir = fixture.directories().get("/").expect("root dir");
    assert_eq!(
        format!("sha256:{}", hex::encode(page_id(&root_dir.root_page_bytes))),
        fixture.metadata_root_id()
    );
    let (root_page, total) = Page::decode(&root_dir.root_page_bytes).expect("decode root page");
    assert_eq!(total, 3);
    assert!(matches!(root_page, Page::Leaf { .. }));

    let smoke_dir = fixture.directories().get("/smoke").expect("smoke dir");
    let (smoke_page, smoke_total) =
        Page::decode(&smoke_dir.root_page_bytes).expect("decode smoke page");
    assert_eq!(smoke_total, 2);
    match smoke_page {
        Page::Leaf { entries } => {
            assert_eq!(entries[0].name, b"run.sh");
            assert_eq!(entries[0].kind, EntryKind::Executable);
            assert_eq!(entries[1].name, b"run_link");
            assert_eq!(entries[1].kind, EntryKind::Symlink);
        }
        other => panic!("expected leaf page for /smoke, got {other:?}"),
    }

    let empty_dir = fixture.directories().get("/empty_dir").expect("empty dir");
    let (_, empty_total) = Page::decode(&empty_dir.root_page_bytes).expect("decode empty page");
    assert_eq!(empty_total, 0);
}

#[test]
fn builds_canonical_branch_metapage_for_wide_directory_over_128_entries() {
    let tmp = TempDir::new().expect("tempdir");
    for i in 0..140 {
        fs::write(tmp.path().join(format!("file_{i:03}.txt")), format!("v{i}"))
            .expect("write file");
    }

    let fixture =
        Mst2Fixture::from_directory(tmp.path(), TEST_COMMIT_SHA, "/").expect("build wide fixture");
    let root = fixture.directories().get("/").expect("root dir");
    let (decoded, total) = Page::decode(&root.root_page_bytes).expect("decode branch root");
    assert_eq!(total, 140);
    assert!(
        matches!(decoded, Page::Branch { .. }),
        "directories with >128 entries must produce canonical MTP2 Branch page"
    );
}

#[tokio::test]
async fn health_and_capabilities_match_scorpiofs_canonical_profile() {
    let tmp = TempDir::new().expect("tempdir");
    fs::write(tmp.path().join("README.md"), "hello mst2\n").expect("write readme");
    let fixture = Mst2Fixture::from_directory(tmp.path(), TEST_COMMIT_SHA, "/project")
        .expect("build fixture");
    let expected_view_id = fixture.view_id().to_owned();
    let expected_snapshot_id = fixture.snapshot_id().to_owned();
    let (base, handle) = spawn_fixture(fixture).await;
    let client = strict_client();

    // 1. GET /health
    let health_resp = client
        .get(format!("{base}/health"))
        .send()
        .await
        .expect("health request");
    assert_eq!(health_resp.status(), StatusCode::OK);
    let health: Mst2HealthResponse = health_resp.json().await.expect("parse health");
    assert_eq!(health.status, "ok");
    assert_eq!(health.view_id, expected_view_id);
    assert_eq!(health.snapshot_id, expected_snapshot_id);
    assert_eq!(health.scope, "/project");

    // 2. GET /api/v2/snapshots/capabilities — verify EVERY canonical scorpiofs invariant.
    let caps_resp = client
        .get(format!("{base}/api/v2/snapshots/capabilities"))
        .send()
        .await
        .expect("capabilities request");
    assert_eq!(caps_resp.status(), StatusCode::OK);
    let caps: Mst2CapabilitiesResponse = caps_resp.json().await.expect("parse capabilities");
    assert_eq!(caps.protocol_versions, vec![2]);
    assert_eq!(caps.metadata_codecs, vec![1]);
    assert_eq!(caps.frame_encodings, vec!["identity".to_owned()]);
    assert!(caps.features.strict_publication);
    assert!(caps.features.directory);
    assert!(caps.features.metadata_pages);
    assert!(caps.features.raw_blob);
    assert!(caps.features.small_objects);
    assert!(!caps.features.region_hints);
    assert!(!caps.features.offline_export);
    // Fixed codec limits enforced by scorpiofs/src/snapshot/capabilities.rs:185-215
    assert_eq!(caps.limits.max_file_bytes, "8796093022208");
    assert_eq!(caps.limits.metadata_page_bytes, 16_384);
    assert_eq!(caps.limits.metadata_leaf_entries, 128);
    assert_eq!(caps.limits.small_object_bytes, 262_144);
    assert_eq!(caps.limits.object_frame_raw_bytes, 1_048_576);
    assert_eq!(caps.limits.chunk_frame_raw_bytes, 1_048_652);
    assert_eq!(caps.limits.chunk_size, 1_048_576);
    assert!(caps.limits.max_path_bytes > 0 && caps.limits.max_path_bytes <= 4096);
    assert!(caps.limits.max_path_components > 0 && caps.limits.max_path_components <= 256);
    assert!(
        caps.limits.max_json_request_bytes > 0 && caps.limits.max_json_request_bytes <= 131_072
    );
    assert!(
        caps.limits.max_json_response_bytes > 0 && caps.limits.max_json_response_bytes <= 1_048_576
    );
    assert!(caps.limits.max_directory_entries > 0 && caps.limits.max_directory_entries <= 256);
    assert!(caps.limits.max_request_items > 0 && caps.limits.max_request_items <= 128);
    assert!(caps.limits.max_metadata_items > 0 && caps.limits.max_metadata_items <= 64);

    handle.abort();
}

#[tokio::test]
async fn resolve_known_and_unknown_view_id() {
    let tmp = TempDir::new().expect("tempdir");
    fs::write(tmp.path().join("BUCK"), "# fixture\n").expect("write BUCK");
    let fixture = Mst2Fixture::from_directory(tmp.path(), TEST_COMMIT_SHA, "/project")
        .expect("build fixture");
    let expected_view_id = derive_mst2_view_id(TEST_COMMIT_SHA).expect("derive view_id");
    let expected_snapshot_id = fixture.snapshot_id().to_owned();
    let expected_metadata_root = fixture.metadata_root_id().to_owned();
    let (base, handle) = spawn_fixture(fixture).await;
    let client = strict_client();

    // 1. Known view_id -> 200 canonical descriptor + lease.
    let ok_resp = client
        .post(format!("{base}/api/v2/snapshots/resolve"))
        .json(&json!({
            "target": { "kind": "view", "view_id": expected_view_id },
            "scope": "/project",
            "delivery": "lazy",
            "lease_seconds": 600,
            "supported_metadata_codecs": [1]
        }))
        .send()
        .await
        .expect("resolve known");
    assert_eq!(ok_resp.status(), StatusCode::OK);
    let resolved: Mst2ResolveResponse = ok_resp.json().await.expect("parse resolve");
    assert_eq!(resolved.descriptor.schema_version, 2);
    assert_eq!(resolved.descriptor.metadata_codec, 1);
    assert_eq!(resolved.descriptor.materialization_policy, 1);
    assert_eq!(resolved.descriptor.fs_semantics, 1);
    assert_eq!(resolved.descriptor.access_projection, 0);
    assert_eq!(resolved.descriptor.scope, "/project");
    assert_eq!(resolved.descriptor.namespace_view_id, expected_view_id);
    assert_eq!(resolved.descriptor.metadata_root, expected_metadata_root);
    assert_eq!(resolved.descriptor.snapshot_id, expected_snapshot_id);
    assert_eq!(resolved.delivery, "lazy");
    assert_eq!(resolved.publication_sequence, "1");
    assert_eq!(resolved.writer_epoch, "1");
    assert_eq!(resolved.authorization_epoch, "1");
    assert!(!resolved.lease_id.is_empty() && resolved.lease_id.len() <= 512);
    let instance_uuid = Uuid::parse_str(&resolved.descriptor.instance_id).expect("uuid");
    assert!(!instance_uuid.is_nil());
    let resolved_at: DateTime<Utc> = resolved.resolved_at.parse().expect("RFC3339 resolved_at");
    let lease_expires_at: DateTime<Utc> = resolved
        .lease_expires_at
        .parse()
        .expect("RFC3339 lease_expires_at");
    assert!(lease_expires_at > resolved_at);

    // Recompute ServingDescriptor::snapshot_id from the wire response to prove integrity!
    let ns_bytes: [u8; 32] = hex::decode(
        resolved
            .descriptor
            .namespace_view_id
            .strip_prefix("sha256:")
            .expect("sha256 prefix"),
    )
    .expect("hex")
    .try_into()
    .expect("32 bytes");
    let root_bytes: [u8; 32] = hex::decode(
        resolved
            .descriptor
            .metadata_root
            .strip_prefix("sha256:")
            .expect("sha256 prefix"),
    )
    .expect("hex")
    .try_into()
    .expect("32 bytes");
    let wire_desc = ServingDescriptor {
        instance_uuid: *instance_uuid.as_bytes(),
        namespace_view_id: ns_bytes,
        scope: resolved.descriptor.scope.clone(),
        metadata_root: root_bytes,
    };
    assert_eq!(
        format!(
            "sha256:{}",
            hex::encode(wire_desc.snapshot_id().expect("recompute sid"))
        ),
        resolved.descriptor.snapshot_id
    );

    // 2. Unknown view_id -> canonical 404 VIEW_NOT_FOUND error envelope.
    let unknown_view =
        derive_mst2_view_id("fedcba9876543210fedcba9876543210fedcba98").expect("other view");
    let not_found_resp = client
        .post(format!("{base}/api/v2/snapshots/resolve"))
        .json(&json!({
            "target": { "kind": "view", "view_id": unknown_view },
            "scope": "/project",
            "delivery": "lazy",
            "lease_seconds": 600,
            "supported_metadata_codecs": [1]
        }))
        .send()
        .await
        .expect("resolve unknown");
    assert_eq!(not_found_resp.status(), StatusCode::NOT_FOUND);
    let err_env: CanonicalErrorEnvelope = not_found_resp.json().await.expect("parse 404 env");
    assert_eq!(err_env.error.code, "VIEW_NOT_FOUND");
    assert!(!err_env.error.request_id.is_empty());
    assert!(!err_env.error.retryable);

    handle.abort();
}

#[tokio::test]
async fn resolve_rejects_mismatched_scope_unsupported_codec_and_malformed_requests() {
    let tmp = TempDir::new().expect("tempdir");
    fs::write(tmp.path().join("a.txt"), "data").expect("write");
    let fixture = Mst2Fixture::from_directory(tmp.path(), TEST_COMMIT_SHA, "/project")
        .expect("build fixture");
    let view_id = fixture.view_id().to_owned();
    let (base, handle) = spawn_fixture(fixture).await;
    let client = strict_client();

    // Wrong scope -> 400 SCOPE_INVALID
    let bad_scope = client
        .post(format!("{base}/api/v2/snapshots/resolve"))
        .json(&json!({
            "target": { "kind": "view", "view_id": view_id },
            "scope": "/other",
            "delivery": "full",
            "lease_seconds": 60
        }))
        .send()
        .await
        .expect("bad scope");
    assert_eq!(bad_scope.status(), StatusCode::BAD_REQUEST);
    let env: CanonicalErrorEnvelope = bad_scope.json().await.expect("json");
    assert_eq!(env.error.code, "SCOPE_INVALID");

    // Unsupported codec -> 422 UNSUPPORTED_CODEC
    let bad_codec = client
        .post(format!("{base}/api/v2/snapshots/resolve"))
        .json(&json!({
            "target": { "kind": "view", "view_id": view_id },
            "scope": "/project",
            "delivery": "lazy",
            "lease_seconds": 60,
            "supported_metadata_codecs": [2]
        }))
        .send()
        .await
        .expect("bad codec");
    assert_eq!(bad_codec.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let env: CanonicalErrorEnvelope = bad_codec.json().await.expect("json");
    assert_eq!(env.error.code, "UNSUPPORTED_CODEC");

    // Zero lease_seconds -> 400 INVALID_REQUEST
    let bad_lease = client
        .post(format!("{base}/api/v2/snapshots/resolve"))
        .json(&json!({
            "target": { "kind": "view", "view_id": view_id },
            "scope": "/project",
            "delivery": "lazy",
            "lease_seconds": 0
        }))
        .send()
        .await
        .expect("bad lease");
    assert_eq!(bad_lease.status(), StatusCode::BAD_REQUEST);
    let env: CanonicalErrorEnvelope = bad_lease.json().await.expect("json");
    assert_eq!(env.error.code, "INVALID_REQUEST");

    // Invalid JSON -> 400 INVALID_REQUEST canonical JSON envelope
    let bad_json = client
        .post(format!("{base}/api/v2/snapshots/resolve"))
        .header("content-type", "application/json")
        .body("{not-json")
        .send()
        .await
        .expect("bad json");
    assert_eq!(bad_json.status(), StatusCode::BAD_REQUEST);
    let env: CanonicalErrorEnvelope = bad_json.json().await.expect("json");
    assert_eq!(env.error.code, "INVALID_REQUEST");

    // Oversized user-supplied view_id / scope / delivery MUST still produce canonical error
    // envelopes strictly within scorpiofs's 1024-char message and 512-char request_id bounds.
    let huge_view = format!("sha256:{}", "a".repeat(4000));
    let huge_view_resp = client
        .post(format!("{base}/api/v2/snapshots/resolve"))
        .json(&json!({
            "target": { "kind": "view", "view_id": huge_view },
            "scope": "/project",
            "delivery": "lazy",
            "lease_seconds": 60
        }))
        .send()
        .await
        .expect("huge view_id");
    assert_eq!(huge_view_resp.status(), StatusCode::NOT_FOUND);
    let env: CanonicalErrorEnvelope = huge_view_resp.json().await.expect("json");
    assert_eq!(env.error.code, "VIEW_NOT_FOUND");
    assert!(env.error.message.chars().count() <= 1024);
    assert!((1..=512).contains(&env.error.request_id.chars().count()));

    let huge_scope = format!("/{}", "s".repeat(4000));
    let huge_scope_resp = client
        .post(format!("{base}/api/v2/snapshots/resolve"))
        .json(&json!({
            "target": { "kind": "view", "view_id": view_id },
            "scope": huge_scope,
            "delivery": "lazy",
            "lease_seconds": 60
        }))
        .send()
        .await
        .expect("huge scope");
    assert_eq!(huge_scope_resp.status(), StatusCode::BAD_REQUEST);
    let env: CanonicalErrorEnvelope = huge_scope_resp.json().await.expect("json");
    assert_eq!(env.error.code, "SCOPE_INVALID");
    assert!(env.error.message.chars().count() <= 1024);

    let huge_delivery = "x".repeat(4000);
    let huge_delivery_resp = client
        .post(format!("{base}/api/v2/snapshots/resolve"))
        .json(&json!({
            "target": { "kind": "view", "view_id": view_id },
            "scope": "/project",
            "delivery": huge_delivery,
            "lease_seconds": 60
        }))
        .send()
        .await
        .expect("huge delivery");
    assert_eq!(huge_delivery_resp.status(), StatusCode::BAD_REQUEST);
    let env: CanonicalErrorEnvelope = huge_delivery_resp.json().await.expect("json");
    assert_eq!(env.error.code, "INVALID_REQUEST");
    assert!(env.error.message.chars().count() <= 1024);

    handle.abort();
}

#[test]
fn enforces_scoped_path_component_and_byte_limits_for_files_and_symlinks() {
    // Scope "/sc" contributes 1 component (3 bytes).
    // 1. Exact component limit: 254 nested dirs + 1 file = 256 scoped components -> OK.
    {
        let tmp = TempDir::new().expect("tempdir");
        let mut dir = tmp.path().to_path_buf();
        for _ in 0..254 {
            dir.push("a");
        }
        fs::create_dir_all(&dir).expect("mkdir 254");
        fs::write(dir.join("f"), b"ok").expect("write file at 256");
        assert!(
            Mst2Fixture::from_directory(tmp.path(), TEST_COMMIT_SHA, "/sc").is_ok(),
            "exact 256 scoped components must succeed"
        );
    }

    // 2. Over component limit for a regular file: 255 nested dirs + 1 file = 257 -> REJECT.
    {
        let tmp = TempDir::new().expect("tempdir");
        let mut dir = tmp.path().to_path_buf();
        for _ in 0..255 {
            dir.push("a");
        }
        fs::create_dir_all(&dir).expect("mkdir 255");
        fs::write(dir.join("f"), b"too deep").expect("write file at 257");
        assert!(
            Mst2Fixture::from_directory(tmp.path(), TEST_COMMIT_SHA, "/sc").is_err(),
            "file at 257 scoped components must fail"
        );
    }

    // 3. Over component limit for a symlink: 255 nested dirs + 1 symlink = 257 -> REJECT.
    {
        let tmp = TempDir::new().expect("tempdir");
        let mut dir = tmp.path().to_path_buf();
        for _ in 0..255 {
            dir.push("a");
        }
        fs::create_dir_all(&dir).expect("mkdir 255");
        symlink("target", dir.join("l")).expect("symlink at 257");
        assert!(
            Mst2Fixture::from_directory(tmp.path(), TEST_COMMIT_SHA, "/sc").is_err(),
            "symlink at 257 scoped components must fail"
        );
    }

    // 4. Scoped byte length limit: exact 4096 bytes -> OK; 4097 bytes -> REJECT.
    // Scope length = 1 + 200 = 201 bytes.
    // 19 nested dirs of 199 bytes each = 19 * 200 = 3800 bytes -> subtotal 4001 bytes.
    // File "/<94 chars>" -> +95 bytes = 4096 bytes (OK); "/<95 chars>" -> +96 bytes = 4097 (REJECT).
    let scope_201 = format!("/{}", "p".repeat(200));
    let seg_199 = "d".repeat(199);
    {
        let tmp = TempDir::new().expect("tempdir");
        let mut dir = tmp.path().to_path_buf();
        for _ in 0..19 {
            dir.push(&seg_199);
        }
        fs::create_dir_all(&dir).expect("mkdir deep bytes");
        fs::write(dir.join("x".repeat(94)), b"exact").expect("write 4096");
        assert!(
            Mst2Fixture::from_directory(tmp.path(), TEST_COMMIT_SHA, &scope_201).is_ok(),
            "exact 4096 scoped bytes must succeed"
        );
    }
    {
        let tmp = TempDir::new().expect("tempdir");
        let mut dir = tmp.path().to_path_buf();
        for _ in 0..19 {
            dir.push(&seg_199);
        }
        fs::create_dir_all(&dir).expect("mkdir deep bytes");
        fs::write(dir.join("x".repeat(95)), b"over").expect("write 4097");
        assert!(
            Mst2Fixture::from_directory(tmp.path(), TEST_COMMIT_SHA, &scope_201).is_err(),
            "4097 scoped bytes must fail"
        );
    }
}
