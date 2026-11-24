use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::validate_id;
use crate::schema::{
    ORION_V1_NAMESPACE, ORION_V1_SCHEMA_VERSION, SchemaVersion, validate_schema_version,
};

/// Shared fail-closed error/result envelope for `orion.v1` surfaces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
#[error("{}: {}", .error.code, .error.message)]
#[serde(deny_unknown_fields)]
pub struct ErrorEnvelope {
    pub namespace: String,
    pub version: u32,
    pub error: ErrorBody,
}

/// Error payload nested under [`ErrorEnvelope`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ErrorBody {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 128))]
    pub request_id: Option<String>,
}

impl ErrorEnvelope {
    pub const INVALID_NAMESPACE: &'static str = "invalid_namespace";
    pub const INVALID_SCHEMA_VERSION: &'static str = "invalid_schema_version";
    pub const INVALID_REQUEST: &'static str = "invalid_request";
    pub const MALFORMED: &'static str = "malformed";
    pub const UNKNOWN_TYPE: &'static str = "unknown_type";
    pub const INVALID_JWT: &'static str = "invalid_jwt";
    pub const ILLEGAL_OBJECT_KEY: &'static str = "illegal_object_key";
    pub const ENVIRONMENT_BOUNDARY: &'static str = "environment_boundary";
    pub const CONFLICT: &'static str = "conflict";
    pub const NOT_FOUND: &'static str = "not_found";
    pub const STALE_LEASE: &'static str = "stale_lease";
    pub const STALE_HEAD_REVISION: &'static str = "stale_head_revision";
    pub const UNAVAILABLE: &'static str = "unavailable";

    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            namespace: ORION_V1_NAMESPACE.to_owned(),
            version: ORION_V1_SCHEMA_VERSION,
            error: ErrorBody {
                code: code.into(),
                message: message.into(),
                request_id: None,
            },
        }
    }

    pub fn invalid_namespace(namespace: &str) -> Self {
        Self::new(
            Self::INVALID_NAMESPACE,
            format!("unsupported contract namespace '{namespace}'"),
        )
    }

    pub fn invalid_schema_version(version: u32) -> Self {
        Self::new(
            Self::INVALID_SCHEMA_VERSION,
            format!("unsupported contract schema version {version}"),
        )
    }

    pub fn malformed(message: impl Into<String>) -> Self {
        Self::new(Self::MALFORMED, message)
    }

    pub fn unknown_type(type_name: &str) -> Self {
        Self::new(
            Self::UNKNOWN_TYPE,
            format!("unsupported wire type '{type_name}'"),
        )
    }

    pub fn code(&self) -> &str {
        &self.error.code
    }

    pub fn validate(&self) -> Result<()> {
        validate_schema_version(&SchemaVersion {
            namespace: self.namespace.clone(),
            version: self.version,
        })?;
        if self.error.code.is_empty() || self.error.message.is_empty() {
            return Err(Self::malformed("error code and message are required"));
        }
        if let Some(request_id) = &self.error.request_id {
            validate_id("request_id", request_id)?;
        }
        Ok(())
    }
}

/// Crate-level result alias using [`ErrorEnvelope`].
pub type Result<T> = std::result::Result<T, ErrorEnvelope>;
