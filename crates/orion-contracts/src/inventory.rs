use std::path::{Path, PathBuf};

/// One frozen `orion.v1` inventory row: owner, version, fixtures, snapshot, and test target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InventoryItem {
    pub id: &'static str,
    pub owner: &'static str,
    pub version: u32,
    pub success_fixture: &'static str,
    pub rejection_fixture: &'static str,
    pub snapshot: &'static str,
    pub test_target: &'static str,
}

/// Single-crate inventory. Mega `/v2` paths are not listed and not compatible.
pub const INVENTORY: &[InventoryItem] = &[
    InventoryItem {
        id: "http.post.v1.tasks",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "http/task.create.success.json",
        rejection_fixture: "http/task.create.rejection.empty-targets.json",
        snapshot: "schema.http.task-create-request.json",
        test_target: "wire_fixtures",
    },
    InventoryItem {
        id: "http.get.v1.ready",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "http/ready.success.json",
        rejection_fixture: "http/ready.unavailable.json",
        snapshot: "schema.http.ready-response.json",
        test_target: "wire_fixtures",
    },
    InventoryItem {
        id: "error.envelope",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "error/envelope.success.json",
        rejection_fixture: "error/envelope.rejection.missing-code.json",
        snapshot: "schema.error-envelope.json",
        test_target: "schema_snapshot",
    },
    InventoryItem {
        id: "ws.register",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "ws/register.success.json",
        rejection_fixture: "ws/unknown-type.rejection.json",
        snapshot: "schema.ws-message.json",
        test_target: "wire_fixtures",
    },
    InventoryItem {
        id: "ws.heartbeat",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "ws/heartbeat.success.json",
        rejection_fixture: "ws/unknown-type.rejection.json",
        snapshot: "schema.ws-message.json",
        test_target: "wire_fixtures",
    },
    InventoryItem {
        id: "ws.task",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "ws/task.success.json",
        rejection_fixture: "ws/unknown-type.rejection.json",
        snapshot: "schema.ws-message.json",
        test_target: "wire_fixtures",
    },
    InventoryItem {
        id: "ws.ack",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "ws/ack.success.json",
        rejection_fixture: "ws/unknown-type.rejection.json",
        snapshot: "schema.ws-message.json",
        test_target: "wire_fixtures",
    },
    InventoryItem {
        id: "ws.output",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "ws/output.success.json",
        rejection_fixture: "ws/unknown-type.rejection.json",
        snapshot: "schema.ws-message.json",
        test_target: "wire_fixtures",
    },
    InventoryItem {
        id: "ws.complete",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "ws/complete.success.json",
        rejection_fixture: "ws/unknown-type.rejection.json",
        snapshot: "schema.ws-message.json",
        test_target: "wire_fixtures",
    },
    InventoryItem {
        id: "ws.target_status",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "ws/target-status.success.json",
        rejection_fixture: "ws/unknown-type.rejection.json",
        snapshot: "schema.ws-message.json",
        test_target: "wire_fixtures",
    },
    InventoryItem {
        id: "ws.cancel",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "ws/cancel.success.json",
        rejection_fixture: "ws/cancel.rejection.missing-lease-id.json",
        snapshot: "schema.ws-message.json",
        test_target: "wire_fixtures",
    },
    InventoryItem {
        id: "sse.log.chunk",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "sse/log.chunk.success.json",
        rejection_fixture: "sse/log.chunk.rejection.sequence-zero.json",
        snapshot: "schema.sse-event.json",
        test_target: "wire_fixtures",
    },
    InventoryItem {
        id: "sse.log.complete",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "sse/log.complete.success.json",
        rejection_fixture: "sse/resume.rejection.illegal-cursor.json",
        snapshot: "schema.sse-event.json",
        test_target: "wire_fixtures",
    },
    InventoryItem {
        id: "jwt.claims",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "jwt/claims.success.json",
        rejection_fixture: "jwt/expired.rejection.json",
        snapshot: "schema.jwt-claims.json",
        test_target: "rejection_cases",
    },
    InventoryItem {
        id: "jwt.server_http",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "jwt/server-http.success.json",
        rejection_fixture: "jwt/scope.rejection.json",
        snapshot: "schema.jwt-claims.json",
        test_target: "wire_fixtures",
    },
    InventoryItem {
        id: "jwt.server_runner",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "jwt/server-runner.success.json",
        rejection_fixture: "jwt/scope.rejection.json",
        snapshot: "schema.jwt-claims.json",
        test_target: "wire_fixtures",
    },
    InventoryItem {
        id: "object_key.log",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "object-key/log.success.json",
        rejection_fixture: "object-key/traversal.rejection.json",
        snapshot: "schema.object-key.json",
        test_target: "rejection_cases",
    },
    InventoryItem {
        id: "object_key.image",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "object-key/image.success.json",
        rejection_fixture: "object-key/image.traversal.rejection.json",
        snapshot: "schema.image-object-key.json",
        test_target: "rejection_cases",
    },
    InventoryItem {
        id: "error.conflict",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "error/conflict.success.json",
        rejection_fixture: "error/envelope.rejection.missing-code.json",
        snapshot: "schema.error-envelope.json",
        test_target: "rejection_cases",
    },
    InventoryItem {
        id: "error.not_found",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "error/not_found.success.json",
        rejection_fixture: "error/envelope.rejection.missing-code.json",
        snapshot: "schema.error-envelope.json",
        test_target: "rejection_cases",
    },
    InventoryItem {
        id: "error.stale_lease",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "error/stale_lease.success.json",
        rejection_fixture: "error/envelope.rejection.missing-code.json",
        snapshot: "schema.error-envelope.json",
        test_target: "rejection_cases",
    },
    InventoryItem {
        id: "error.unavailable",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "error/unavailable.success.json",
        rejection_fixture: "error/envelope.rejection.missing-code.json",
        snapshot: "schema.error-envelope.json",
        test_target: "rejection_cases",
    },
    InventoryItem {
        id: "object_key.log.manifest",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "object-key/log.manifest.success.json",
        rejection_fixture: "object-key/log.manifest.traversal.rejection.json",
        snapshot: "schema.log-manifest-object-key.json",
        test_target: "rejection_cases",
    },
    InventoryItem {
        id: "log.manifest",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "log/manifest.success.json",
        rejection_fixture: "log/manifest.rejection.sequence-zero.json",
        snapshot: "schema.log-manifest.json",
        test_target: "rejection_cases",
    },
    InventoryItem {
        id: "sse.encode",
        owner: "orion-contracts",
        version: 1,
        success_fixture: "sse/log.chunk.success.json",
        rejection_fixture: "sse/log.chunk.rejection.sequence-zero.json",
        snapshot: "schema.sse-event.json",
        test_target: "wire_fixtures",
    },
];

/// Directory containing JSON fixtures shipped with this crate.
pub fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

/// Directory containing JSON Schema / OpenAPI snapshots.
pub fn snapshots_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("snapshots")
}

pub fn fixture_path(relative: &str) -> PathBuf {
    fixtures_dir().join(relative)
}

pub fn snapshot_path(relative: &str) -> PathBuf {
    snapshots_dir().join(relative)
}

pub fn crate_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}
