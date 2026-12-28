//! Shared `orion.v1` contract types, fixtures, and schema snapshots.
//!
//! HTTP, WebSocket, SSE, JWT claims, and object-key grammar are frozen here.
//! This crate does not implement servers, JWT middleware, or persistence.

#![deny(unsafe_code)]

pub mod error;
pub mod http;
pub mod ids;
pub mod inventory;
pub mod jwt;
pub mod object_key;
pub mod openapi;
pub mod schema;
pub mod sse;
pub mod ws;

pub use error::{ErrorBody, ErrorEnvelope, Result};
pub use http::{
    HealthResponse, ReadyResponse, RetryRequest, RetryResponse, TargetStatusItem,
    TargetStatusListResponse, TaskCancelResponse, TaskCreateRequest, TaskCreateResponse,
    TaskGetResponse, TaskListResponse, TaskOperation, TaskSourceRef, TaskSummaryItem,
    WorkerSessionItem, WorkerSessionListResponse,
};
pub use inventory::{INVENTORY, InventoryItem, fixture_path, snapshot_path};
pub use jwt::{
    JwtClaims, JwtPolicy, OwnedJwtKey, OwnedJwtKeyRing, OwnedJwtPolicy, SERVER_HTTP_JWT_POLICY,
    SERVER_RUNNER_JWT_POLICY, TEST_JWT_POLICY,
};
pub use object_key::{ImageObjectKey, LogManifest, LogManifestObjectKey, LogObjectKey};
pub use openapi::openapi_v1;
pub use schema::{
    ORION_V1_NAMESPACE, ORION_V1_SCHEMA_VERSION, SchemaVersion, schema_version,
    validate_schema_version,
};
pub use sse::{SseEvent, decode_sse_event, encode_sse_event, parse_resume_cursor};
pub use ws::{WsMessage, decode_ws_message};
