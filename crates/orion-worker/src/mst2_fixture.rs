//! Offline canonical MST/2 HTTP fixture core for `scorpiofs v0.4.1`.
//!
//! Builds an immutable in-memory snapshot tree from a read-only local directory
//! using canonical `mst2-codec` `Page` / `ServingDescriptor` encoding and
//! `derive_mst2_view_id(commit_sha)`, and serves the canonical discovery and
//! resolve endpoints (`/health`, `/api/v2/snapshots/capabilities`,
//! `/api/v2/snapshots/resolve`).

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{Duration as ChronoDuration, SecondsFormat, Utc};
use mst2_codec::CodecError;
use mst2_codec::descriptor::{
    ACCESS_PROJECTION_EXACT_FULL, FS_SEMANTICS_LINUX_CODE_V1, MATERIALIZATION_POLICY_GIT_RAW_V1,
    METADATA_CODEC, SCHEMA_VERSION, ServingDescriptor, validate_scope,
};
use mst2_codec::metapage::{Entry, EntryKind, Page, page_id};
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

    /// Builds the Axum router serving discovery & resolve endpoints.
    pub fn router(self: Arc<Self>) -> Router {
        Router::new()
            .route("/health", get(health_handler))
            .route("/api/v2/snapshots/capabilities", get(capabilities_handler))
            .route(
                "/api/v2/snapshots/resolve",
                post(resolve_handler).layer(DefaultBodyLimit::max(MAX_JSON_REQUEST_BYTES)),
            )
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
