//! Offline canonical MST/2 HTTP fixture core for `scorpiofs v0.4.1`.
//!
//! Builds an immutable in-memory snapshot tree from a read-only local directory
//! using canonical `mst2-codec` `Page` / `ServingDescriptor` encoding and
//! `derive_mst2_view_id(commit_sha)`, and serves the canonical discovery and
//! resolve endpoints (`/health`, `/api/v2/snapshots/capabilities`,
//! `/api/v2/snapshots/resolve`).

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use chrono::{Duration as ChronoDuration, SecondsFormat, Utc};
use mst2_codec::CodecError;
use mst2_codec::descriptor::{
    ACCESS_PROJECTION_EXACT_FULL, FS_SEMANTICS_LINUX_CODE_V1, MATERIALIZATION_POLICY_GIT_RAW_V1,
    METADATA_CODEC, SCHEMA_VERSION, ServingDescriptor, validate_scope,
};
use mst2_codec::metapage::{Entry, EntryKind, MAX_DEPTH, Page, page_id};
use mst2_codec::treeframe::{
    EndPayload, META_MAX_PAGES, META_MAX_RAW, MetaPayload, OBJECT_MAX_COUNT, OBJECT_MAX_LEN,
    OBJECT_MAX_RAW, ObjectPayload,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

use crate::scorpio::derive_mst2_view_id;

/// Canonical non-nil RFC 4122 UUID v4 used by the offline MST/2 fixture server.
pub const DEFAULT_FIXTURE_INSTANCE_ID: &str = "11111111-2222-4333-8444-555555555555";
const DEFAULT_INSTANCE_UUID_BYTES: [u8; 16] = [
    0x11, 0x11, 0x11, 0x11, 0x22, 0x22, 0x43, 0x33, 0x84, 0x44, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55,
];

/// Maximum single file size loaded into the in-memory offline fixture (64 MiB).
pub const MAX_FIXTURE_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum canonical JSON request body size advertised in capabilities (128 KiB).
pub const MAX_JSON_REQUEST_BYTES: usize = 131_072;
/// Maximum canonical path length in bytes (spec 02 / capabilities limit).
const MAX_PATH_BYTES: usize = 4096;
/// Maximum canonical path component depth (spec 02 / capabilities limit).
const MAX_PATH_COMPONENTS: usize = 256;
/// Canonical TreeFrame v2 MIME type required by `scorpiofs`.
pub const TREEFRAME_CONTENT_TYPE: &str = "application/vnd.mega.treeframe;version=2";
/// Maximum total unique raw bytes returned by a single `POST /objects` batch (8 MiB).
const MAX_SMALL_BATCH_BYTES: u64 = 8_388_608;
/// Maximum canonical error message length (strictly below scorpiofs's 1024-char bound).
const MAX_CANONICAL_ERROR_MESSAGE_CHARS: usize = 256;
/// Upper bound applied to requested resolve lease duration (24 hours).
const MAX_LEASE_SECONDS: u64 = 86_400;

#[derive(Debug, Error)]
pub enum Mst2FixtureError {
    #[error("invalid MST/2 fixture input: {reason}")]
    InvalidInput { reason: String },

    #[error("filesystem I/O error ({context}): {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },

    #[error("mst2-codec error ({context}): {source}")]
    Codec {
        context: String,
        #[source]
        source: CodecError,
    },

    #[error("unsupported filesystem entry type at '{path}'")]
    UnsupportedFileType { path: String },
}

/// Immutable in-memory representation of a canonical directory node.
#[derive(Debug, Clone)]
pub struct FixtureDirectory {
    pub entries: Vec<Entry>,
    pub root_page_id: [u8; 32],
    pub root_page_bytes: Vec<u8>,
}

/// Immutable in-memory representation of a file or symlink blob.
#[derive(Debug, Clone)]
pub struct FixtureBlob {
    pub kind: EntryKind,
    pub bytes: Vec<u8>,
    pub digest: [u8; 32],
    pub digest_str: String,
}

/// Response payload for `GET /health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mst2HealthResponse {
    pub status: String,
    pub view_id: String,
    pub snapshot_id: String,
    pub scope: String,
}

/// Canonical capability feature advertisement matching `scorpiofs` `CanonicalCapabilityFeatures`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mst2CapabilityFeatures {
    pub strict_publication: bool,
    pub directory: bool,
    pub lookup: bool,
    pub metadata_pages: bool,
    pub raw_blob: bool,
    pub small_objects: bool,
    pub chunk_reads: bool,
    pub full_hydration: bool,
    pub region_hints: bool,
    pub offline_export: bool,
}

/// Canonical capability limits advertisement matching `scorpiofs` `LimitsWire`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mst2CapabilityLimits {
    pub max_file_bytes: String,
    pub max_path_bytes: u32,
    pub max_path_components: u32,
    pub metadata_page_bytes: u32,
    pub metadata_leaf_entries: u32,
    pub max_json_request_bytes: u32,
    pub max_json_response_bytes: u32,
    pub max_directory_entries: u32,
    pub max_request_items: u32,
    pub max_metadata_items: u32,
    pub small_object_bytes: u32,
    pub small_batch_bytes: u32,
    pub object_frame_raw_bytes: u32,
    pub chunk_frame_raw_bytes: u32,
    pub frame_wire_bytes: u32,
    pub zstd_window_bytes: u32,
    pub chunk_size: u32,
    pub chunk_batch_bytes: u32,
}

/// Response payload for `GET /api/v2/snapshots/capabilities`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mst2CapabilitiesResponse {
    pub protocol_versions: Vec<u16>,
    pub metadata_codecs: Vec<u16>,
    pub frame_encodings: Vec<String>,
    pub features: Mst2CapabilityFeatures,
    pub limits: Mst2CapabilityLimits,
}

/// Target selector for `POST /api/v2/snapshots/resolve`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Mst2ResolveTarget {
    Latest,
    View { view_id: String },
}

/// Request payload for `POST /api/v2/snapshots/resolve`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mst2ResolveRequest {
    pub target: Mst2ResolveTarget,
    pub scope: String,
    pub delivery: String,
    pub lease_seconds: u64,
    #[serde(default)]
    pub supported_metadata_codecs: Option<Vec<u16>>,
}

/// Canonical wire representation of `ServingDescriptor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mst2DescriptorWire {
    pub schema_version: u16,
    pub metadata_codec: u16,
    pub instance_id: String,
    pub namespace_view_id: String,
    pub scope: String,
    pub materialization_policy: u16,
    pub fs_semantics: u16,
    pub access_projection: u16,
    pub metadata_root: String,
    pub snapshot_id: String,
}

/// Canonical response payload for `POST /api/v2/snapshots/resolve`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mst2ResolveResponse {
    pub descriptor: Mst2DescriptorWire,
    pub publication_sequence: String,
    pub writer_epoch: String,
    pub lease_id: String,
    pub lease_expires_at: String,
    pub authorization_epoch: String,
    pub resolved_at: String,
    pub delivery: String,
}

/// Inner detail of a canonical MST/2 HTTP error envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanonicalErrorDetail {
    pub code: String,
    pub message: String,
    pub request_id: String,
    pub retryable: bool,
}

/// Canonical MST/2 HTTP error envelope parsed by `scorpiofs::snapshot::error_wire`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanonicalErrorEnvelope {
    pub error: CanonicalErrorDetail,
}

/// Read-only in-memory canonical MST/2 snapshot fixture.
#[derive(Debug)]
pub struct Mst2Fixture {
    commit_sha: String,
    view_id: String,
    instance_id: String,
    scope: String,
    descriptor: ServingDescriptor,
    metadata_root_id: String,
    snapshot_id: String,
    directories: HashMap<String, FixtureDirectory>,
    blobs: HashMap<String, FixtureBlob>,
    request_counter: AtomicU64,
    stream_counter: AtomicU32,
}

impl Mst2Fixture {
    /// Reads `root_dir` read-only and builds a canonical MST/2 snapshot bound to
    /// `view_id = derive_mst2_view_id(commit_sha)` and `scope`.
    pub fn from_directory(
        root_dir: impl AsRef<Path>,
        commit_sha: impl AsRef<str>,
        scope: impl Into<String>,
    ) -> Result<Self, Mst2FixtureError> {
        let root_dir = root_dir.as_ref();
        let commit_sha = commit_sha.as_ref().to_owned();
        let scope = scope.into();

        validate_scope(&scope).map_err(|source| Mst2FixtureError::Codec {
            context: format!("validate scope '{scope}'"),
            source,
        })?;

        let view_id =
            derive_mst2_view_id(&commit_sha).map_err(|err| Mst2FixtureError::InvalidInput {
                reason: err.to_string(),
            })?;
        let view_id_bytes = parse_sha256_digest(&view_id)?;

        let root_meta = fs::metadata(root_dir).map_err(|source| Mst2FixtureError::Io {
            context: format!("stat root directory '{}'", root_dir.display()),
            source,
        })?;
        if !root_meta.is_dir() {
            return Err(Mst2FixtureError::InvalidInput {
                reason: format!("fixture root '{}' must be a directory", root_dir.display()),
            });
        }

        let scope_components = count_scope_components(&scope);
        let mut directories = HashMap::new();
        let mut blobs = HashMap::new();
        let metadata_root = build_directory_tree(
            root_dir,
            "/",
            &scope,
            scope_components,
            0,
            &mut directories,
            &mut blobs,
        )?;

        let instance_uuid = Uuid::from_bytes(DEFAULT_INSTANCE_UUID_BYTES);
        let descriptor = ServingDescriptor {
            instance_uuid: *instance_uuid.as_bytes(),
            namespace_view_id: view_id_bytes,
            scope: scope.clone(),
            metadata_root,
        };
        let snapshot_id_bytes =
            descriptor
                .snapshot_id()
                .map_err(|source| Mst2FixtureError::Codec {
                    context: "compute ServingDescriptor snapshot_id".to_owned(),
                    source,
                })?;

        Ok(Self {
            commit_sha,
            view_id,
            instance_id: instance_uuid.to_string(),
            scope,
            descriptor,
            metadata_root_id: format_sha256(&metadata_root),
            snapshot_id: format_sha256(&snapshot_id_bytes),
            directories,
            blobs,
            request_counter: AtomicU64::new(1),
            stream_counter: AtomicU32::new(1),
        })
    }

    pub fn commit_sha(&self) -> &str {
        &self.commit_sha
    }

    pub fn view_id(&self) -> &str {
        &self.view_id
    }

    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    pub fn scope(&self) -> &str {
        &self.scope
    }

    pub fn descriptor(&self) -> &ServingDescriptor {
        &self.descriptor
    }

    pub fn metadata_root_id(&self) -> &str {
        &self.metadata_root_id
    }

    pub fn snapshot_id(&self) -> &str {
        &self.snapshot_id
    }

    pub fn directories(&self) -> &HashMap<String, FixtureDirectory> {
        &self.directories
    }

    pub fn blobs(&self) -> &HashMap<String, FixtureBlob> {
        &self.blobs
    }

    pub fn descriptor_wire(&self) -> Mst2DescriptorWire {
        Mst2DescriptorWire {
            schema_version: SCHEMA_VERSION,
            metadata_codec: METADATA_CODEC,
            instance_id: self.instance_id.clone(),
            namespace_view_id: self.view_id.clone(),
            scope: self.scope.clone(),
            materialization_policy: MATERIALIZATION_POLICY_GIT_RAW_V1,
            fs_semantics: FS_SEMANTICS_LINUX_CODE_V1,
            access_projection: ACCESS_PROJECTION_EXACT_FULL,
            metadata_root: self.metadata_root_id.clone(),
            snapshot_id: self.snapshot_id.clone(),
        }
    }

    pub fn capabilities_response(&self) -> Mst2CapabilitiesResponse {
        Mst2CapabilitiesResponse {
            protocol_versions: vec![2],
            metadata_codecs: vec![1],
            frame_encodings: vec!["identity".to_owned()],
            features: Mst2CapabilityFeatures {
                strict_publication: true,
                directory: true,
                lookup: true,
                metadata_pages: true,
                raw_blob: true,
                small_objects: true,
                chunk_reads: false,
                full_hydration: true,
                region_hints: false,
                offline_export: false,
            },
            limits: Mst2CapabilityLimits {
                max_file_bytes: "8796093022208".to_owned(),
                max_path_bytes: 4096,
                max_path_components: 256,
                metadata_page_bytes: 16_384,
                metadata_leaf_entries: 128,
                max_json_request_bytes: MAX_JSON_REQUEST_BYTES as u32,
                max_json_response_bytes: 1_048_576,
                max_directory_entries: 256,
                max_request_items: 128,
                max_metadata_items: 64,
                small_object_bytes: 262_144,
                small_batch_bytes: 8_388_608,
                object_frame_raw_bytes: 1_048_576,
                chunk_frame_raw_bytes: 1_048_652,
                frame_wire_bytes: 2_097_152,
                zstd_window_bytes: 8_388_608,
                chunk_size: 1_048_576,
                chunk_batch_bytes: 134_217_728,
            },
        }
    }

    fn next_request_id(&self) -> String {
        let seq = self.request_counter.fetch_add(1, Ordering::Relaxed);
        format!("mst2-fixture-{seq}")
    }

    fn next_lease_id(&self) -> String {
        let seq = self.request_counter.fetch_add(1, Ordering::Relaxed);
        format!("mst2-fixture-lease-{seq}")
    }

    fn next_stream_id(&self) -> u32 {
        loop {
            let cur = self.stream_counter.fetch_add(1, Ordering::Relaxed);
            if cur != 0 {
                return cur;
            }
        }
    }

    /// Builds the Axum router serving discovery, resolve, metadata/pages, objects,
    /// blob, and lease management endpoints.
    pub fn router(self: Arc<Self>) -> Router {
        Router::new()
            .route("/health", get(health_handler))
            .route("/api/v2/snapshots/capabilities", get(capabilities_handler))
            .route(
                "/api/v2/snapshots/resolve",
                post(resolve_handler).layer(DefaultBodyLimit::max(MAX_JSON_REQUEST_BYTES)),
            )
            .route(
                "/api/v2/snapshots/leases/{lease_id}/renew",
                post(renew_lease_handler).layer(DefaultBodyLimit::max(MAX_JSON_REQUEST_BYTES)),
            )
            .route(
                "/api/v2/snapshots/leases/{lease_id}",
                delete(release_lease_handler),
            )
            .route(
                "/api/v2/snapshots/{sid}/metadata/pages",
                post(metadata_pages_handler).layer(DefaultBodyLimit::max(MAX_JSON_REQUEST_BYTES)),
            )
            .route(
                "/api/v2/snapshots/{sid}/objects",
                post(objects_handler).layer(DefaultBodyLimit::max(MAX_JSON_REQUEST_BYTES)),
            )
            .route("/api/v2/snapshots/{sid}/blob", get(blob_handler))
            .with_state(self)
    }
}

async fn health_handler(State(fixture): State<Arc<Mst2Fixture>>) -> Json<Mst2HealthResponse> {
    Json(Mst2HealthResponse {
        status: "ok".to_owned(),
        view_id: fixture.view_id.clone(),
        snapshot_id: fixture.snapshot_id.clone(),
        scope: fixture.scope.clone(),
    })
}

async fn capabilities_handler(
    State(fixture): State<Arc<Mst2Fixture>>,
) -> Json<Mst2CapabilitiesResponse> {
    Json(fixture.capabilities_response())
}

fn canonical_error(
    status: StatusCode,
    code: &str,
    message: impl Into<String>,
    request_id: String,
    retryable: bool,
) -> Response {
    let raw_message = message.into();
    let bounded_message: String = raw_message
        .chars()
        .take(MAX_CANONICAL_ERROR_MESSAGE_CHARS)
        .collect();
    (
        status,
        Json(CanonicalErrorEnvelope {
            error: CanonicalErrorDetail {
                code: code.to_owned(),
                message: bounded_message,
                request_id,
                retryable,
            },
        }),
    )
        .into_response()
}

async fn resolve_handler(State(fixture): State<Arc<Mst2Fixture>>, body: Bytes) -> Response {
    let request_id = fixture.next_request_id();
    let req: Mst2ResolveRequest = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(_) => {
            return canonical_error(
                StatusCode::BAD_REQUEST,
                "INVALID_REQUEST",
                "invalid resolve request JSON",
                request_id,
                false,
            );
        }
    };

    if req.delivery != "lazy" && req.delivery != "full" {
        return canonical_error(
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST",
            "unsupported delivery mode (expected 'lazy' or 'full')",
            request_id,
            false,
        );
    }

    if req.lease_seconds == 0 {
        return canonical_error(
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST",
            "lease_seconds must be greater than zero",
            request_id,
            false,
        );
    }

    if let Some(ref codecs) = req.supported_metadata_codecs
        && !codecs.contains(&METADATA_CODEC)
    {
        return canonical_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "UNSUPPORTED_CODEC",
            "metadata codec 1 is required",
            request_id,
            false,
        );
    }

    if req.scope != fixture.scope {
        return canonical_error(
            StatusCode::BAD_REQUEST,
            "SCOPE_INVALID",
            "requested scope does not match fixture scope",
            request_id,
            false,
        );
    }

    match &req.target {
        Mst2ResolveTarget::Latest => {}
        Mst2ResolveTarget::View { view_id } => {
            if view_id != &fixture.view_id {
                return canonical_error(
                    StatusCode::NOT_FOUND,
                    "VIEW_NOT_FOUND",
                    "unknown namespace view_id",
                    request_id,
                    false,
                );
            }
        }
    }

    let now = Utc::now();
    let lease_secs = req.lease_seconds.min(MAX_LEASE_SECONDS) as i64;
    let expires = now + ChronoDuration::seconds(lease_secs);

    (
        StatusCode::OK,
        Json(Mst2ResolveResponse {
            descriptor: fixture.descriptor_wire(),
            publication_sequence: "1".to_owned(),
            writer_epoch: "1".to_owned(),
            lease_id: fixture.next_lease_id(),
            lease_expires_at: expires.to_rfc3339_opts(SecondsFormat::Secs, true),
            authorization_epoch: "1".to_owned(),
            resolved_at: now.to_rfc3339_opts(SecondsFormat::Secs, true),
            delivery: req.delivery,
        }),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RenewLeaseRequest {
    #[serde(default = "default_lease_seconds")]
    lease_seconds: u64,
}

fn default_lease_seconds() -> u64 {
    600
}

#[derive(Debug, Serialize)]
struct RenewLeaseResponse {
    lease_id: String,
    lease_expires_at: String,
    authorization_epoch: String,
}

async fn renew_lease_handler(
    State(fixture): State<Arc<Mst2Fixture>>,
    AxumPath(lease_id): AxumPath<String>,
    body: Bytes,
) -> Response {
    let request_id = fixture.next_request_id();
    if lease_id.is_empty() || lease_id.chars().count() > 512 {
        return canonical_error(
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST",
            "invalid lease_id",
            request_id,
            false,
        );
    }
    let req: RenewLeaseRequest = if body.is_empty() {
        RenewLeaseRequest {
            lease_seconds: default_lease_seconds(),
        }
    } else {
        match serde_json::from_slice(&body) {
            Ok(parsed) => parsed,
            Err(_) => {
                return canonical_error(
                    StatusCode::BAD_REQUEST,
                    "INVALID_REQUEST",
                    "invalid lease renewal JSON",
                    request_id,
                    false,
                );
            }
        }
    };
    if req.lease_seconds == 0 {
        return canonical_error(
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST",
            "lease_seconds must be greater than zero",
            request_id,
            false,
        );
    }
    let now = Utc::now();
    let expires = now + ChronoDuration::seconds(req.lease_seconds.min(MAX_LEASE_SECONDS) as i64);
    (
        StatusCode::OK,
        Json(RenewLeaseResponse {
            lease_id,
            lease_expires_at: expires.to_rfc3339_opts(SecondsFormat::Secs, true),
            authorization_epoch: "1".to_owned(),
        }),
    )
        .into_response()
}

async fn release_lease_handler(AxumPath(_lease_id): AxumPath<String>) -> StatusCode {
    StatusCode::NO_CONTENT
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MetadataPagesRequest {
    items: Vec<MetadataPageRequestItem>,
    #[serde(default)]
    encoding: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MetadataPageRequestItem {
    directory_path: String,
    #[serde(default)]
    route: Vec<u8>,
    #[serde(default)]
    expected_digest: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ObjectsBatchRequest {
    items: Vec<ObjectBatchItem>,
    #[serde(default)]
    encoding: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ObjectBatchItem {
    path: String,
    expected_digest: String,
}

fn validate_optional_identity_encoding(
    encoding: Option<&str>,
    request_id: &str,
) -> Option<Response> {
    if let Some(enc) = encoding
        && enc != "identity"
    {
        return Some(canonical_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "UNSUPPORTED_CODEC",
            "only identity treeframe encoding is supported",
            request_id.to_owned(),
            false,
        ));
    }
    None
}

fn build_treeframe_response(
    snapshot_id: &str,
    request_digest_str: &str,
    wire: Vec<u8>,
    request_id: String,
) -> Response {
    match Response::builder()
        .status(StatusCode::OK)
        .header("content-type", TREEFRAME_CONTENT_TYPE)
        .header("x-mega-snapshot-id", snapshot_id)
        .header("x-mega-request-digest", request_digest_str)
        .body(Body::from(wire))
    {
        Ok(resp) => resp,
        Err(_) => canonical_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "INTERNAL",
            "failed to build treeframe response",
            request_id,
            true,
        ),
    }
}

async fn metadata_pages_handler(
    State(fixture): State<Arc<Mst2Fixture>>,
    AxumPath(snapshot_id): AxumPath<String>,
    body: Bytes,
) -> Response {
    let request_id = fixture.next_request_id();
    if snapshot_id != fixture.snapshot_id {
        return canonical_error(
            StatusCode::GONE,
            "SNAPSHOT_GONE",
            "unknown snapshot_id",
            request_id,
            false,
        );
    }

    let req: MetadataPagesRequest = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(_) => {
            return canonical_error(
                StatusCode::BAD_REQUEST,
                "INVALID_REQUEST",
                "invalid metadata/pages request JSON",
                request_id,
                false,
            );
        }
    };

    if let Some(resp) = validate_optional_identity_encoding(req.encoding.as_deref(), &request_id) {
        return resp;
    }

    if req.items.is_empty() {
        return canonical_error(
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST",
            "metadata/pages batch must contain at least one item",
            request_id,
            false,
        );
    }
    if req.items.len() > META_MAX_PAGES {
        return canonical_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "LIMIT_EXCEEDED",
            "metadata/pages batch exceeds 64 items",
            request_id,
            false,
        );
    }

    let mut seen: HashSet<[u8; 32]> = HashSet::new();
    let mut pages: Vec<([u8; 32], Vec<u8>)> = Vec::new();

    for item in &req.items {
        if validate_scope(&item.directory_path).is_err() {
            return canonical_error(
                StatusCode::BAD_REQUEST,
                "INVALID_REQUEST",
                "non-canonical directory_path",
                request_id,
                false,
            );
        }
        if item.route.len() > MAX_DEPTH {
            return canonical_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "LIMIT_EXCEEDED",
                "metadata route depth exceeds 255",
                request_id,
                false,
            );
        }
        let Some(dir) = fixture.directories.get(&item.directory_path) else {
            if fixture.blobs.contains_key(&item.directory_path) {
                return canonical_error(
                    StatusCode::CONFLICT,
                    "NOT_DIRECTORY",
                    "requested path is not a directory",
                    request_id,
                    false,
                );
            }
            return canonical_error(
                StatusCode::NOT_FOUND,
                "PATH_NOT_FOUND",
                "directory_path not found",
                request_id,
                false,
            );
        };

        let route_pages = match Page::pages_along_route(&dir.entries, &item.route) {
            Ok(p) => p,
            Err(_) => {
                return canonical_error(
                    StatusCode::NOT_FOUND,
                    "PATH_NOT_FOUND",
                    "metadata route not found in directory",
                    request_id,
                    false,
                );
            }
        };

        if let Some(expected_str) = item.expected_digest.as_deref() {
            let Ok(expected_digest) = parse_sha256_digest(expected_str) else {
                return canonical_error(
                    StatusCode::BAD_REQUEST,
                    "INVALID_REQUEST",
                    "invalid expected_digest format",
                    request_id,
                    false,
                );
            };
            let Some(target_page) = route_pages.last() else {
                return canonical_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "INTERNAL",
                    "empty metadata route witness list",
                    request_id,
                    true,
                );
            };
            if page_id(target_page) != expected_digest {
                return canonical_error(
                    StatusCode::CONFLICT,
                    "EXPECTED_DIGEST_MISMATCH",
                    "metadata page digest does not match expected_digest",
                    request_id,
                    false,
                );
            }
        }

        for page_bytes in route_pages {
            let pid = page_id(&page_bytes);
            if seen.insert(pid) {
                pages.push((pid, page_bytes));
            }
        }
    }

    let request_body_sha256 = sha256_bytes(&body);
    let request_digest_str = format_sha256(&request_body_sha256);
    let logical_bytes: u64 = pages.iter().map(|(_, bytes)| bytes.len() as u64).sum();
    let stream_id = fixture.next_stream_id();

    let mut wire = Vec::new();
    let mut sequence: u64 = 0;

    // Pack pages into canonical MetaPayload frames respecting META_MAX_PAGES and META_MAX_RAW.
    let mut frame_pages: Vec<([u8; 32], Vec<u8>)> = Vec::new();
    let mut frame_raw_len: usize = 4; // u32 page count header
    for (pid, page_bytes) in &pages {
        let entry_len = 32 + 4 + page_bytes.len();
        let would_overflow = !frame_pages.is_empty()
            && (frame_pages.len() >= META_MAX_PAGES
                || frame_raw_len.saturating_add(entry_len) > META_MAX_RAW);
        if would_overflow {
            let encoded = match (MetaPayload {
                pages: std::mem::take(&mut frame_pages),
            })
            .encode(stream_id, sequence)
            {
                Ok(b) => b,
                Err(_) => {
                    return canonical_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "INTERNAL",
                        "failed encoding MetaPayload frame",
                        request_id,
                        true,
                    );
                }
            };
            wire.extend_from_slice(&encoded);
            sequence += 1;
            frame_raw_len = 4;
        }
        frame_raw_len = frame_raw_len.saturating_add(entry_len);
        frame_pages.push((*pid, page_bytes.clone()));
    }
    if !frame_pages.is_empty() {
        let encoded = match (MetaPayload { pages: frame_pages }).encode(stream_id, sequence) {
            Ok(b) => b,
            Err(_) => {
                return canonical_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "INTERNAL",
                    "failed encoding MetaPayload frame",
                    request_id,
                    true,
                );
            }
        };
        wire.extend_from_slice(&encoded);
        sequence += 1;
    }

    let Ok(request_item_count) = u32::try_from(req.items.len()) else {
        return canonical_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "LIMIT_EXCEEDED",
            "request item count overflow",
            request_id,
            false,
        );
    };
    let Ok(unique_unit_count) = u32::try_from(pages.len()) else {
        return canonical_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "LIMIT_EXCEEDED",
            "unique page count overflow",
            request_id,
            false,
        );
    };

    wire.extend_from_slice(
        &EndPayload {
            request_item_count,
            unique_unit_count,
            logical_bytes,
            request_body_sha256,
        }
        .encode(stream_id, sequence),
    );

    build_treeframe_response(&snapshot_id, &request_digest_str, wire, request_id)
}

async fn objects_handler(
    State(fixture): State<Arc<Mst2Fixture>>,
    AxumPath(snapshot_id): AxumPath<String>,
    body: Bytes,
) -> Response {
    let request_id = fixture.next_request_id();
    if snapshot_id != fixture.snapshot_id {
        return canonical_error(
            StatusCode::GONE,
            "SNAPSHOT_GONE",
            "unknown snapshot_id",
            request_id,
            false,
        );
    }

    let req: ObjectsBatchRequest = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(_) => {
            return canonical_error(
                StatusCode::BAD_REQUEST,
                "INVALID_REQUEST",
                "invalid objects request JSON",
                request_id,
                false,
            );
        }
    };

    if let Some(resp) = validate_optional_identity_encoding(req.encoding.as_deref(), &request_id) {
        return resp;
    }

    if req.items.is_empty() {
        return canonical_error(
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST",
            "objects batch must contain at least one item",
            request_id,
            false,
        );
    }
    if req.items.len() > OBJECT_MAX_COUNT {
        return canonical_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "LIMIT_EXCEEDED",
            "objects batch exceeds 128 items",
            request_id,
            false,
        );
    }

    let mut seen: HashSet<[u8; 32]> = HashSet::new();
    let mut objects: Vec<([u8; 32], Vec<u8>)> = Vec::new();
    let mut logical_bytes: u64 = 0;

    for item in &req.items {
        if item.path == "/" || validate_scope(&item.path).is_err() {
            return canonical_error(
                StatusCode::BAD_REQUEST,
                "INVALID_REQUEST",
                "non-canonical object path",
                request_id,
                false,
            );
        }
        let Ok(expected_digest) = parse_sha256_digest(&item.expected_digest) else {
            return canonical_error(
                StatusCode::BAD_REQUEST,
                "INVALID_REQUEST",
                "invalid expected_digest format",
                request_id,
                false,
            );
        };
        let Some(blob) = fixture.blobs.get(&item.path) else {
            if fixture.directories.contains_key(&item.path) {
                return canonical_error(
                    StatusCode::CONFLICT,
                    "NOT_FILE",
                    "requested path is a directory",
                    request_id,
                    false,
                );
            }
            return canonical_error(
                StatusCode::NOT_FOUND,
                "PATH_NOT_FOUND",
                "object path not found",
                request_id,
                false,
            );
        };
        if blob.digest != expected_digest {
            return canonical_error(
                StatusCode::CONFLICT,
                "EXPECTED_DIGEST_MISMATCH",
                "object content digest does not match expected_digest",
                request_id,
                false,
            );
        }
        if blob.bytes.len() > OBJECT_MAX_LEN as usize {
            return canonical_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "OBJECT_TOO_LARGE",
                "object exceeds 256 KiB small-object limit (use /blob)",
                request_id,
                false,
            );
        }
        if seen.insert(blob.digest) {
            logical_bytes = logical_bytes.saturating_add(blob.bytes.len() as u64);
            if logical_bytes > MAX_SMALL_BATCH_BYTES {
                return canonical_error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "LIMIT_EXCEEDED",
                    "objects batch exceeds 8 MiB unique byte budget",
                    request_id,
                    false,
                );
            }
            objects.push((blob.digest, blob.bytes.clone()));
        }
    }

    let request_body_sha256 = sha256_bytes(&body);
    let request_digest_str = format_sha256(&request_body_sha256);
    let stream_id = fixture.next_stream_id();

    let mut wire = Vec::new();
    let mut sequence: u64 = 0;

    // Pack objects into canonical ObjectPayload frames respecting OBJECT_MAX_COUNT and OBJECT_MAX_RAW.
    let mut frame_objects: Vec<([u8; 32], Vec<u8>)> = Vec::new();
    let mut frame_raw_len: usize = 4; // u32 object count header
    for (cid, data) in &objects {
        let entry_len = 32 + 4 + data.len();
        let would_overflow = !frame_objects.is_empty()
            && (frame_objects.len() >= OBJECT_MAX_COUNT
                || frame_raw_len.saturating_add(entry_len) > OBJECT_MAX_RAW);
        if would_overflow {
            let encoded = match (ObjectPayload {
                objects: std::mem::take(&mut frame_objects),
            })
            .encode(stream_id, sequence)
            {
                Ok(b) => b,
                Err(_) => {
                    return canonical_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "INTERNAL",
                        "failed encoding ObjectPayload frame",
                        request_id,
                        true,
                    );
                }
            };
            wire.extend_from_slice(&encoded);
            sequence += 1;
            frame_raw_len = 4;
        }
        frame_raw_len = frame_raw_len.saturating_add(entry_len);
        frame_objects.push((*cid, data.clone()));
    }
    if !frame_objects.is_empty() {
        let encoded = match (ObjectPayload {
            objects: frame_objects,
        })
        .encode(stream_id, sequence)
        {
            Ok(b) => b,
            Err(_) => {
                return canonical_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "INTERNAL",
                    "failed encoding ObjectPayload frame",
                    request_id,
                    true,
                );
            }
        };
        wire.extend_from_slice(&encoded);
        sequence += 1;
    }

    let Ok(request_item_count) = u32::try_from(req.items.len()) else {
        return canonical_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "LIMIT_EXCEEDED",
            "request item count overflow",
            request_id,
            false,
        );
    };
    let Ok(unique_unit_count) = u32::try_from(objects.len()) else {
        return canonical_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "LIMIT_EXCEEDED",
            "unique object count overflow",
            request_id,
            false,
        );
    };

    wire.extend_from_slice(
        &EndPayload {
            request_item_count,
            unique_unit_count,
            logical_bytes,
            request_body_sha256,
        }
        .encode(stream_id, sequence),
    );

    build_treeframe_response(&snapshot_id, &request_digest_str, wire, request_id)
}

async fn blob_handler(
    State(fixture): State<Arc<Mst2Fixture>>,
    AxumPath(snapshot_id): AxumPath<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let request_id = fixture.next_request_id();
    if snapshot_id != fixture.snapshot_id {
        return canonical_error(
            StatusCode::GONE,
            "SNAPSHOT_GONE",
            "unknown snapshot_id",
            request_id,
            false,
        );
    }

    let Some(path) = query.get("path") else {
        return canonical_error(
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST",
            "missing required path query parameter",
            request_id,
            false,
        );
    };
    if path == "/" || validate_scope(path).is_err() {
        return canonical_error(
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST",
            "non-canonical blob path",
            request_id,
            false,
        );
    }

    let Some(expected_digest_str) = query.get("expected_digest") else {
        return canonical_error(
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST",
            "missing required expected_digest query parameter",
            request_id,
            false,
        );
    };
    let Ok(expected_digest) = parse_sha256_digest(expected_digest_str) else {
        return canonical_error(
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST",
            "invalid expected_digest format",
            request_id,
            false,
        );
    };

    let Some(blob) = fixture.blobs.get(path) else {
        if fixture.directories.contains_key(path) {
            return canonical_error(
                StatusCode::CONFLICT,
                "NOT_FILE",
                "requested path is a directory",
                request_id,
                false,
            );
        }
        return canonical_error(
            StatusCode::NOT_FOUND,
            "PATH_NOT_FOUND",
            "blob path not found",
            request_id,
            false,
        );
    };

    if blob.digest != expected_digest {
        return canonical_error(
            StatusCode::CONFLICT,
            "EXPECTED_DIGEST_MISMATCH",
            "blob content digest does not match expected_digest",
            request_id,
            false,
        );
    }

    let etag = format!("\"{}\"", blob.digest_str);
    match Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/octet-stream")
        .header("etag", etag)
        .header("x-mega-snapshot-id", &snapshot_id)
        .body(Body::from(blob.bytes.clone()))
    {
        Ok(resp) => resp,
        Err(_) => canonical_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "INTERNAL",
            "failed to build blob response",
            request_id,
            true,
        ),
    }
}

fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize().into()
}

fn format_sha256(digest: &[u8; 32]) -> String {
    format!("sha256:{}", hex::encode(digest))
}

fn parse_sha256_digest(value: &str) -> Result<[u8; 32], Mst2FixtureError> {
    let Some(hex_part) = value.strip_prefix("sha256:") else {
        return Err(Mst2FixtureError::InvalidInput {
            reason: format!("digest '{value}' missing sha256: prefix"),
        });
    };
    let decoded = hex::decode(hex_part).map_err(|err| Mst2FixtureError::InvalidInput {
        reason: format!("invalid sha256 hex '{value}': {err}"),
    })?;
    let bytes: [u8; 32] = decoded
        .try_into()
        .map_err(|_| Mst2FixtureError::InvalidInput {
            reason: format!("digest '{value}' must be 32 bytes"),
        })?;
    Ok(bytes)
}

fn read_bounded_file(path: &Path) -> Result<Vec<u8>, Mst2FixtureError> {
    let file = File::open(path).map_err(|source| Mst2FixtureError::Io {
        context: format!("open file '{}'", path.display()),
        source,
    })?;
    let mut buf = Vec::new();
    file.take(MAX_FIXTURE_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|source| Mst2FixtureError::Io {
            context: format!("read file '{}'", path.display()),
            source,
        })?;
    if (buf.len() as u64) > MAX_FIXTURE_FILE_BYTES {
        return Err(Mst2FixtureError::InvalidInput {
            reason: format!(
                "file '{}' exceeds fixture limit of {MAX_FIXTURE_FILE_BYTES} bytes",
                path.display()
            ),
        });
    }
    Ok(buf)
}

fn count_scope_components(scope: &str) -> usize {
    if scope == "/" {
        0
    } else {
        scope[1..].split('/').count()
    }
}

fn join_and_validate_scoped_path(
    scope: &str,
    scope_components: usize,
    parent: &str,
    name: &str,
    child_depth: usize,
) -> Result<String, Mst2FixtureError> {
    let total_components = scope_components.saturating_add(child_depth);
    if total_components > MAX_PATH_COMPONENTS {
        return Err(Mst2FixtureError::InvalidInput {
            reason: format!(
                "scoped path component count ({total_components}) exceeds {MAX_PATH_COMPONENTS}"
            ),
        });
    }
    let rel_path = if parent == "/" {
        format!("/{name}")
    } else {
        format!("{parent}/{name}")
    };
    let full_scoped_len = if scope == "/" {
        rel_path.len()
    } else {
        scope.len().saturating_add(rel_path.len())
    };
    if full_scoped_len > MAX_PATH_BYTES {
        return Err(Mst2FixtureError::InvalidInput {
            reason: format!("scoped path byte length ({full_scoped_len}) exceeds {MAX_PATH_BYTES}"),
        });
    }
    Ok(rel_path)
}

fn build_directory_tree(
    disk_dir: &Path,
    logical_dir: &str,
    scope: &str,
    scope_components: usize,
    depth: usize,
    directories: &mut HashMap<String, FixtureDirectory>,
    blobs: &mut HashMap<String, FixtureBlob>,
) -> Result<[u8; 32], Mst2FixtureError> {
    if scope_components.saturating_add(depth) > MAX_PATH_COMPONENTS {
        return Err(Mst2FixtureError::InvalidInput {
            reason: format!("directory depth exceeds {MAX_PATH_COMPONENTS} at '{logical_dir}'"),
        });
    }

    let read_dir = fs::read_dir(disk_dir).map_err(|source| Mst2FixtureError::Io {
        context: format!("read directory '{}'", disk_dir.display()),
        source,
    })?;

    let mut children: Vec<(String, PathBuf)> = Vec::new();
    for entry_res in read_dir {
        let dir_entry = entry_res.map_err(|source| Mst2FixtureError::Io {
            context: format!("iterate directory '{}'", disk_dir.display()),
            source,
        })?;
        let os_name = dir_entry.file_name();
        let Some(name) = os_name.to_str() else {
            return Err(Mst2FixtureError::InvalidInput {
                reason: format!("non-UTF-8 entry name in directory '{}'", disk_dir.display()),
            });
        };
        if name.is_empty()
            || name.len() > 255
            || name == "."
            || name == ".."
            || name.contains('/')
            || name.contains('\0')
        {
            return Err(Mst2FixtureError::InvalidInput {
                reason: format!("invalid canonical entry name '{name}'"),
            });
        }
        children.push((name.to_owned(), dir_entry.path()));
    }

    // Sort strictly ascending by raw UTF-8 name bytes as required by MTP2.
    children.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

    let mut entries = Vec::with_capacity(children.len());
    let child_depth = depth.saturating_add(1);
    for (name, child_disk_path) in children {
        let child_logical_path = join_and_validate_scoped_path(
            scope,
            scope_components,
            logical_dir,
            &name,
            child_depth,
        )?;
        let meta =
            fs::symlink_metadata(&child_disk_path).map_err(|source| Mst2FixtureError::Io {
                context: format!("lstat '{}'", child_disk_path.display()),
                source,
            })?;
        let file_type = meta.file_type();
        if file_type.is_dir() {
            let child_root = build_directory_tree(
                &child_disk_path,
                &child_logical_path,
                scope,
                scope_components,
                child_depth,
                directories,
                blobs,
            )?;
            entries.push(Entry::dir(name.as_bytes(), child_root));
        } else if file_type.is_file() {
            let bytes = read_bounded_file(&child_disk_path)?;
            let digest = sha256_bytes(&bytes);
            let kind = if (meta.permissions().mode() & 0o111) != 0 {
                EntryKind::Executable
            } else {
                EntryKind::Regular
            };
            entries.push(Entry::file(
                kind,
                name.as_bytes(),
                bytes.len() as u64,
                digest,
            ));
            blobs.insert(
                child_logical_path,
                FixtureBlob {
                    kind,
                    bytes,
                    digest,
                    digest_str: format_sha256(&digest),
                },
            );
        } else if file_type.is_symlink() {
            let target =
                fs::read_link(&child_disk_path).map_err(|source| Mst2FixtureError::Io {
                    context: format!("readlink '{}'", child_disk_path.display()),
                    source,
                })?;
            let target_bytes = target.as_os_str().as_bytes().to_vec();
            if target_bytes.is_empty() || target_bytes.contains(&0) {
                return Err(Mst2FixtureError::InvalidInput {
                    reason: format!("invalid symlink target at '{child_logical_path}'"),
                });
            }
            let digest = sha256_bytes(&target_bytes);
            entries.push(Entry::file(
                EntryKind::Symlink,
                name.as_bytes(),
                target_bytes.len() as u64,
                digest,
            ));
            blobs.insert(
                child_logical_path,
                FixtureBlob {
                    kind: EntryKind::Symlink,
                    bytes: target_bytes,
                    digest,
                    digest_str: format_sha256(&digest),
                },
            );
        } else {
            return Err(Mst2FixtureError::UnsupportedFileType {
                path: child_logical_path,
            });
        }
    }

    let root_page_bytes = Page::build(&entries).map_err(|source| Mst2FixtureError::Codec {
        context: format!("encode canonical MTP2 page for '{logical_dir}'"),
        source,
    })?;
    // Verify canonical round-trip decode so any structural violation fails immediately.
    Page::decode(&root_page_bytes).map_err(|source| Mst2FixtureError::Codec {
        context: format!("verify canonical MTP2 page for '{logical_dir}'"),
        source,
    })?;
    let root_page_id = page_id(&root_page_bytes);
    directories.insert(
        logical_dir.to_owned(),
        FixtureDirectory {
            entries,
            root_page_id,
            root_page_bytes,
        },
    );
    Ok(root_page_id)
}
