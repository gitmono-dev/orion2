//! Shared `orion.v1` contract helpers.
//!
//! PT01-01 only publishes the schema version helper and error/result envelope.
//! HTTP, WebSocket, SSE, and JWT wire types belong to later PT-01 cards.

#![deny(unsafe_code)]

pub mod error;
pub mod schema;

pub use error::{ErrorEnvelope, Result};
pub use schema::{
    ORION_V1_NAMESPACE, ORION_V1_SCHEMA_VERSION, SchemaVersion, schema_version,
    validate_schema_version,
};
