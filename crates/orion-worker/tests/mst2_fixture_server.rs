use std::fs;
use std::net::TcpListener as StdTcpListener;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use mst2_codec::descriptor::ServingDescriptor;
use mst2_codec::metapage::{EntryKind, Page, page_id};
use mst2_codec::treeframe::{Frame, parse_stream};
use orion_worker::mst2_fixture::TREEFRAME_CONTENT_TYPE;
use orion_worker::{
    CanonicalErrorEnvelope, DEFAULT_FIXTURE_INSTANCE_ID, Mst2CapabilitiesResponse, Mst2Fixture,
    Mst2HealthResponse, Mst2ResolveResponse, derive_mst2_view_id,
};
use reqwest::StatusCode;
use serde_json::json;
use sha2::{Digest, Sha256};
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

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    format!("sha256:{}", hex::encode(h.finalize()))
}

fn sha256_raw(bytes: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().into()
}

fn reserve_free_port() -> u16 {
    let listener = StdTcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("addr").port()
}

#[tokio::test]
async fn metadata_pages_returns_canonical_treeframe_v2_with_required_headers() {
    let tmp = TempDir::new().expect("tempdir");
    fs::create_dir_all(tmp.path().join("smoke")).expect("mkdir smoke");
    fs::write(tmp.path().join(".buckconfig"), "[cells]\nroot = .\n").expect("write");
    fs::write(tmp.path().join("smoke/BUCK"), "# buck\n").expect("write");
    // Also add a wide directory (>128 entries) to exercise non-empty radix routes.
    fs::create_dir_all(tmp.path().join("wide")).expect("mkdir wide");
    for i in 0..140 {
        fs::write(
            tmp.path().join(format!("wide/f_{i:03}.txt")),
            format!("content-{i}"),
        )
        .expect("write wide");
    }

    let fixture = Mst2Fixture::from_directory(tmp.path(), TEST_COMMIT_SHA, "/project")
        .expect("build fixture");
    let snapshot_id = fixture.snapshot_id().to_owned();
    let root_id = fixture.metadata_root_id().to_owned();
    let smoke_id = format!(
        "sha256:{}",
        hex::encode(
            fixture
                .directories()
                .get("/smoke")
                .expect("smoke dir")
                .root_page_id
        )
    );
    let wide_root = fixture.directories().get("/wide").expect("wide dir");
    let (wide_decoded, _) = Page::decode(&wide_root.root_page_bytes).expect("decode wide");
    let first_child = match wide_decoded {
        Page::Branch { children, .. } => children[0].clone(),
        other => panic!("expected branch page for /wide, got {other:?}"),
    };
    let wide_child_id = format!("sha256:{}", hex::encode(first_child.child_page_id));

    let (base, handle) = spawn_fixture(fixture).await;
    let client = strict_client();

    let req_body = serde_json::to_vec(&json!({
        "items": [
            { "directory_path": "/", "route": [], "expected_digest": root_id },
            { "directory_path": "/smoke", "route": [], "expected_digest": smoke_id },
            { "directory_path": "/wide", "route": [first_child.label], "expected_digest": wide_child_id }
        ],
        "encoding": "identity"
    }))
    .expect("json");
    let expected_req_digest = sha256_hex(&req_body);

    let resp = client
        .post(format!(
            "{base}/api/v2/snapshots/{snapshot_id}/metadata/pages"
        ))
        .header("content-type", "application/json")
        .body(req_body.clone())
        .send()
        .await
        .expect("metadata/pages request");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some(TREEFRAME_CONTENT_TYPE)
    );
    assert_eq!(
        resp.headers()
            .get("x-mega-snapshot-id")
            .and_then(|v| v.to_str().ok()),
        Some(snapshot_id.as_str())
    );
    assert_eq!(
        resp.headers()
            .get("x-mega-request-digest")
            .and_then(|v| v.to_str().ok()),
        Some(expected_req_digest.as_str())
    );

    let raw = resp.bytes().await.expect("bytes");
    let frames = parse_stream(&raw).expect("parse treeframe v2 stream");
    assert!(frames.len() >= 2);
    let mut received_pages = Vec::new();
    let mut end_payload = None;
    for frame in frames {
        match frame {
            Frame::Meta(meta) => received_pages.extend(meta.pages),
            Frame::End(end) => end_payload = Some(end),
            other => panic!("unexpected frame kind: {other:?}"),
        }
    }
    // 4 unique pages: "/", "/smoke", "/wide" root witness, and "/wide" child page.
    assert_eq!(received_pages.len(), 4);
    for (pid, bytes) in &received_pages {
        assert_eq!(&page_id(bytes), pid);
        Page::decode(bytes).expect("every returned page must decode canonically");
    }
    let end = end_payload.expect("must terminate with EndPayload");
    assert_eq!(end.request_item_count, 3);
    assert_eq!(end.unique_unit_count, 4);
    assert_eq!(
        end.logical_bytes,
        received_pages
            .iter()
            .map(|(_, b)| b.len() as u64)
            .sum::<u64>()
    );
    assert_eq!(end.request_body_sha256, sha256_raw(&req_body));

    // Negative: digest mismatch -> 409 EXPECTED_DIGEST_MISMATCH; wrong snapshot -> 410 SNAPSHOT_GONE.
    let bad_digest = client
        .post(format!("{base}/api/v2/snapshots/{snapshot_id}/metadata/pages"))
        .json(&json!({
            "items": [{ "directory_path": "/", "route": [], "expected_digest": format!("sha256:{}", "00".repeat(32)) }]
        }))
        .send()
        .await
        .expect("bad digest");
    assert_eq!(bad_digest.status(), StatusCode::CONFLICT);
    let env: CanonicalErrorEnvelope = bad_digest.json().await.expect("json");
    assert_eq!(env.error.code, "EXPECTED_DIGEST_MISMATCH");

    let bad_sid = client
        .post(format!(
            "{base}/api/v2/snapshots/sha256:{}/metadata/pages",
            "ff".repeat(32)
        ))
        .json(&json!({ "items": [{ "directory_path": "/", "route": [] }] }))
        .send()
        .await
        .expect("bad sid");
    assert_eq!(bad_sid.status(), StatusCode::GONE);
    let env: CanonicalErrorEnvelope = bad_sid.json().await.expect("json");
    assert_eq!(env.error.code, "SNAPSHOT_GONE");

    handle.abort();
}

#[tokio::test]
async fn objects_returns_canonical_treeframe_v2_and_validates_digests_and_paths() {
    let tmp = TempDir::new().expect("tempdir");
    fs::create_dir_all(tmp.path().join("smoke")).expect("mkdir");
    let content_a = b"[cells]\nroot = .\n".to_vec();
    let content_b = b"smoke_cmd(name = \"ok\")\n".to_vec();
    fs::write(tmp.path().join(".buckconfig"), &content_a).expect("write a");
    fs::write(tmp.path().join("smoke/BUCK"), &content_b).expect("write b");
    // Duplicate content alias to verify deduplication in ObjectPayload & EndPayload.
    fs::write(tmp.path().join("smoke/BUCK.copy"), &content_b).expect("write alias");

    let fixture = Mst2Fixture::from_directory(tmp.path(), TEST_COMMIT_SHA, "/project")
        .expect("build fixture");
    let snapshot_id = fixture.snapshot_id().to_owned();
    let digest_a = sha256_hex(&content_a);
    let digest_b = sha256_hex(&content_b);
    let (base, handle) = spawn_fixture(fixture).await;
    let client = strict_client();

    let req_body = serde_json::to_vec(&json!({
        "items": [
            { "path": "/.buckconfig", "expected_digest": digest_a },
            { "path": "/smoke/BUCK", "expected_digest": digest_b },
            { "path": "/smoke/BUCK.copy", "expected_digest": digest_b }
        ]
    }))
    .expect("json");
    let expected_req_digest = sha256_hex(&req_body);

    let resp = client
        .post(format!("{base}/api/v2/snapshots/{snapshot_id}/objects"))
        .header("content-type", "application/json")
        .body(req_body.clone())
        .send()
        .await
        .expect("objects request");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some(TREEFRAME_CONTENT_TYPE)
    );
    assert_eq!(
        resp.headers()
            .get("x-mega-snapshot-id")
            .and_then(|v| v.to_str().ok()),
        Some(snapshot_id.as_str())
    );
    assert_eq!(
        resp.headers()
            .get("x-mega-request-digest")
            .and_then(|v| v.to_str().ok()),
        Some(expected_req_digest.as_str())
    );

    let raw = resp.bytes().await.expect("bytes");
    let frames = parse_stream(&raw).expect("parse objects stream");
    let mut got = std::collections::HashMap::new();
    let mut end_payload = None;
    for frame in frames {
        match frame {
            Frame::Object(obj) => {
                for (cid, bytes) in obj.objects {
                    assert!(got.insert(cid, bytes).is_none(), "duplicate content_id");
                }
            }
            Frame::End(end) => end_payload = Some(end),
            other => panic!("unexpected frame: {other:?}"),
        }
    }
    assert_eq!(got.len(), 2);
    assert_eq!(got.get(&sha256_raw(&content_a)), Some(&content_a));
    assert_eq!(got.get(&sha256_raw(&content_b)), Some(&content_b));
    let end = end_payload.expect("EndPayload");
    assert_eq!(end.request_item_count, 3);
    assert_eq!(end.unique_unit_count, 2);
    assert_eq!(
        end.logical_bytes,
        (content_a.len() + content_b.len()) as u64
    );
    assert_eq!(end.request_body_sha256, sha256_raw(&req_body));

    // Negative: digest mismatch -> 409; traversal path -> 400; directory path -> 409 NOT_FILE.
    let mismatch = client
        .post(format!("{base}/api/v2/snapshots/{snapshot_id}/objects"))
        .json(&json!({
            "items": [{ "path": "/.buckconfig", "expected_digest": digest_b }]
        }))
        .send()
        .await
        .expect("mismatch");
    assert_eq!(mismatch.status(), StatusCode::CONFLICT);
    let env: CanonicalErrorEnvelope = mismatch.json().await.expect("json");
    assert_eq!(env.error.code, "EXPECTED_DIGEST_MISMATCH");

    let traversal = client
        .post(format!("{base}/api/v2/snapshots/{snapshot_id}/objects"))
        .json(&json!({
            "items": [{ "path": "/../etc/passwd", "expected_digest": digest_a }]
        }))
        .send()
        .await
        .expect("traversal");
    assert_eq!(traversal.status(), StatusCode::BAD_REQUEST);
    let env: CanonicalErrorEnvelope = traversal.json().await.expect("json");
    assert_eq!(env.error.code, "INVALID_REQUEST");

    let dir_as_file = client
        .post(format!("{base}/api/v2/snapshots/{snapshot_id}/objects"))
        .json(&json!({
            "items": [{ "path": "/smoke", "expected_digest": digest_a }]
        }))
        .send()
        .await
        .expect("dir as file");
    assert_eq!(dir_as_file.status(), StatusCode::CONFLICT);
    let env: CanonicalErrorEnvelope = dir_as_file.json().await.expect("json");
    assert_eq!(env.error.code, "NOT_FILE");

    handle.abort();
}

fn blob_url(base: &str, snapshot_id: &str, params: &[(&str, &str)]) -> String {
    url::Url::parse_with_params(
        &format!("{base}/api/v2/snapshots/{snapshot_id}/blob"),
        params,
    )
    .expect("build blob url")
    .into()
}

#[tokio::test]
async fn blob_verifies_expected_digest_and_returns_exact_bytes() {
    let tmp = TempDir::new().expect("tempdir");
    // Include a >256 KiB binary file to exercise the raw /blob path.
    let large_bytes: Vec<u8> = (0..(300 * 1024)).map(|i| (i % 251) as u8).collect();
    fs::write(tmp.path().join("payload.bin"), &large_bytes).expect("write large");
    let expected_digest = sha256_hex(&large_bytes);

    let fixture = Mst2Fixture::from_directory(tmp.path(), TEST_COMMIT_SHA, "/project")
        .expect("build fixture");
    let snapshot_id = fixture.snapshot_id().to_owned();
    let (base, handle) = spawn_fixture(fixture).await;
    let client = strict_client();

    // Positive: matching expected_digest returns exact bytes + ETag + snapshot header.
    let ok = client
        .get(blob_url(
            &base,
            &snapshot_id,
            &[
                ("path", "/payload.bin"),
                ("expected_digest", expected_digest.as_str()),
            ],
        ))
        .send()
        .await
        .expect("blob get");
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(
        ok.headers()
            .get("x-mega-snapshot-id")
            .and_then(|v| v.to_str().ok()),
        Some(snapshot_id.as_str())
    );
    assert_eq!(
        ok.headers().get("etag").and_then(|v| v.to_str().ok()),
        Some(format!("\"{expected_digest}\"").as_str())
    );
    let got_bytes = ok.bytes().await.expect("blob bytes");
    assert_eq!(got_bytes.as_ref(), large_bytes.as_slice());

    // Negative: digest mismatch -> 409 EXPECTED_DIGEST_MISMATCH
    let bad_digest_val = format!("sha256:{}", "11".repeat(32));
    let bad_digest = client
        .get(blob_url(
            &base,
            &snapshot_id,
            &[
                ("path", "/payload.bin"),
                ("expected_digest", bad_digest_val.as_str()),
            ],
        ))
        .send()
        .await
        .expect("blob mismatch");
    assert_eq!(bad_digest.status(), StatusCode::CONFLICT);
    let env: CanonicalErrorEnvelope = bad_digest.json().await.expect("json");
    assert_eq!(env.error.code, "EXPECTED_DIGEST_MISMATCH");

    // Negative: missing expected_digest -> 400 INVALID_REQUEST
    let missing_digest = client
        .get(blob_url(&base, &snapshot_id, &[("path", "/payload.bin")]))
        .send()
        .await
        .expect("blob missing digest");
    assert_eq!(missing_digest.status(), StatusCode::BAD_REQUEST);

    // Negative: path traversal -> 400 INVALID_REQUEST
    let traversal = client
        .get(blob_url(
            &base,
            &snapshot_id,
            &[
                ("path", "/../secret"),
                ("expected_digest", expected_digest.as_str()),
            ],
        ))
        .send()
        .await
        .expect("blob traversal");
    assert_eq!(traversal.status(), StatusCode::BAD_REQUEST);

    // Negative: missing path -> 404 PATH_NOT_FOUND
    let missing = client
        .get(blob_url(
            &base,
            &snapshot_id,
            &[
                ("path", "/does-not-exist.bin"),
                ("expected_digest", expected_digest.as_str()),
            ],
        ))
        .send()
        .await
        .expect("blob missing");
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    let env: CanonicalErrorEnvelope = missing.json().await.expect("json");
    assert_eq!(env.error.code, "PATH_NOT_FOUND");

    handle.abort();
}

#[tokio::test]
async fn orion_mst2_fixture_binary_starts_serves_health_and_exits_cleanly() {
    let bin = env!("CARGO_BIN_EXE_orion-mst2-fixture");

    // Missing required flags -> non-zero exit code.
    let bad_cli = Command::new(bin)
        .args(["--root", "/tmp"])
        .output()
        .expect("run bad cli");
    assert!(!bad_cli.status.success());

    let tmp = TempDir::new().expect("tempdir");
    fs::write(tmp.path().join("hello.txt"), b"hello-bin\n").expect("write hello");
    let port = reserve_free_port();
    let listen = format!("127.0.0.1:{port}");
    let expected_view_id = derive_mst2_view_id(TEST_COMMIT_SHA).expect("derive view");

    let mut child = Command::new(bin)
        .args([
            "--root",
            tmp.path().to_str().expect("utf8"),
            "--commit-sha",
            TEST_COMMIT_SHA,
            "--scope",
            "/project",
            "--listen",
            &listen,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn orion-mst2-fixture");

    let client = strict_client();
    let health_url = format!("http://{listen}/health");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut health: Option<Mst2HealthResponse> = None;
    while Instant::now() < deadline {
        if let Ok(resp) = client.get(&health_url).send().await
            && resp.status() == StatusCode::OK
        {
            health = Some(resp.json().await.expect("parse health"));
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let health = health.expect("orion-mst2-fixture /health did not become ready");
    assert_eq!(health.status, "ok");
    assert_eq!(health.view_id, expected_view_id);
    assert_eq!(health.scope, "/project");

    // Also probe /blob on the live standalone binary to verify full wiring!
    let digest = sha256_hex(b"hello-bin\n");
    let blob_resp = client
        .get(blob_url(
            &format!("http://{listen}"),
            &health.snapshot_id,
            &[("path", "/hello.txt"), ("expected_digest", digest.as_str())],
        ))
        .send()
        .await
        .expect("live blob");
    assert_eq!(blob_resp.status(), StatusCode::OK);
    assert_eq!(
        blob_resp.bytes().await.expect("bytes").as_ref(),
        b"hello-bin\n"
    );

    // Send SIGTERM and assert clean exit 0.
    // SAFETY: sending SIGTERM to our own child process PID.
    let rc = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    assert_eq!(rc, 0, "SIGTERM failed");
    let exit_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < exit_deadline {
        if let Some(status) = child.try_wait().expect("try_wait") {
            assert!(
                status.success(),
                "orion-mst2-fixture must exit 0 on SIGTERM, got {status:?}"
            );
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let _ = child.kill();
    let _ = child.wait();
    panic!("orion-mst2-fixture did not exit promptly on SIGTERM");
}
