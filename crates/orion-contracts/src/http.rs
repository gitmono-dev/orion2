use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::{ErrorEnvelope, Result};
use crate::ids::{validate_id, validate_target};
use crate::schema::{
    ORION_V1_NAMESPACE, ORION_V1_SCHEMA_VERSION, SchemaVersion, schema_version,
    validate_schema_version,
};

/// `POST /v1/tasks` request body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskCreateRequest {
    pub namespace: String,
    pub version: u32,
    pub environment_id: String,
    #[schemars(length(min = 1))]
    pub targets: Vec<String>,
}

impl TaskCreateRequest {
    pub fn example() -> Self {
        Self {
            namespace: ORION_V1_NAMESPACE.to_owned(),
            version: ORION_V1_SCHEMA_VERSION,
            environment_id: "env01".to_owned(),
            targets: vec!["//app:server".to_owned()],
        }
    }

    pub fn validate(&self) -> Result<()> {
        validate_schema_version(&SchemaVersion {
            namespace: self.namespace.clone(),
            version: self.version,
        })?;
        validate_id("environment_id", &self.environment_id)?;
        if self.targets.is_empty() {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "targets must not be empty",
            ));
        }
        for target in &self.targets {
            validate_target(target)?;
        }
        Ok(())
    }
}

/// `POST /v1/tasks` success response body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskCreateResponse {
    pub namespace: String,
    pub version: u32,
    pub task_id: String,
    pub attempt_id: String,
    pub status: String,
}

impl TaskCreateResponse {
    pub fn accepted(task_id: impl Into<String>, attempt_id: impl Into<String>) -> Self {
        let version = schema_version();
        Self {
            namespace: version.namespace,
            version: version.version,
            task_id: task_id.into(),
            attempt_id: attempt_id.into(),
            status: "accepted".to_owned(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        validate_schema_version(&SchemaVersion {
            namespace: self.namespace.clone(),
            version: self.version,
        })?;
        validate_id("task_id", &self.task_id)?;
        validate_id("attempt_id", &self.attempt_id)?;
        if self.status != "accepted" {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "task create status must be 'accepted'",
            ));
        }
        Ok(())
    }
}
