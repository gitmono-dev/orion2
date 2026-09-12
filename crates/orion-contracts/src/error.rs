use serde::{Deserialize, Serialize};

/// Shared fail-closed error/result envelope for `orion.v1` surfaces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{code}: {message}")]
#[serde(deny_unknown_fields)]
pub struct ErrorEnvelope {
    pub code: String,
    pub message: String,
}

impl ErrorEnvelope {
    pub const INVALID_NAMESPACE: &'static str = "invalid_namespace";
    pub const INVALID_SCHEMA_VERSION: &'static str = "invalid_schema_version";

    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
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
}

/// Crate-level result alias using [`ErrorEnvelope`].
pub type Result<T> = std::result::Result<T, ErrorEnvelope>;
