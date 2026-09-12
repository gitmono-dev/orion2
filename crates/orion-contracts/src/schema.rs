use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::{ErrorEnvelope, Result};

/// Frozen contract namespace for PT-01 wire types.
pub const ORION_V1_NAMESPACE: &str = "orion.v1";

/// Frozen schema version for the `orion.v1` namespace.
pub const ORION_V1_SCHEMA_VERSION: u32 = 1;

/// Namespace plus numeric schema version carried on contract payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SchemaVersion {
    pub namespace: String,
    pub version: u32,
}

impl SchemaVersion {
    /// Returns the frozen `orion.v1` schema version.
    pub fn orion_v1() -> Self {
        Self {
            namespace: ORION_V1_NAMESPACE.to_owned(),
            version: ORION_V1_SCHEMA_VERSION,
        }
    }
}

/// Returns the frozen `orion.v1` schema version helper value.
pub fn schema_version() -> SchemaVersion {
    SchemaVersion::orion_v1()
}

/// Accepts only the frozen `orion.v1` namespace and version.
pub fn validate_schema_version(candidate: &SchemaVersion) -> Result<()> {
    if candidate.namespace != ORION_V1_NAMESPACE {
        return Err(ErrorEnvelope::invalid_namespace(&candidate.namespace));
    }
    if candidate.version != ORION_V1_SCHEMA_VERSION {
        return Err(ErrorEnvelope::invalid_schema_version(candidate.version));
    }
    Ok(())
}
