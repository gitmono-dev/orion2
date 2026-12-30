use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::{ErrorEnvelope, Result};
use crate::http::{TaskOperation, TaskSourceRef};
use crate::ids::validate_id;
use crate::schema::{SchemaVersion, validate_schema_version};
use crate::sse::validate_sequence;

/// Worker WebSocket frame for the frozen `orion.v1` inventory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum WsMessage {
    Register {
        namespace: String,
        version: u32,
        worker_id: String,
        hostname: String,
        environment_id: String,
    },
    Heartbeat {
        namespace: String,
        version: u32,
        worker_id: String,
    },
    Task {
        namespace: String,
        version: u32,
        worker_id: String,
        environment_id: String,
        task_id: String,
        attempt_id: String,
        lease_id: String,
        targets: Vec<String>,
        #[serde(default, skip_serializing_if = "TaskOperation::is_build")]
        operation: TaskOperation,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<TaskSourceRef>,
    },
    Ack {
        namespace: String,
        version: u32,
        worker_id: String,
        task_id: String,
        attempt_id: String,
        lease_id: String,
        accepted: bool,
    },
    Output {
        namespace: String,
        version: u32,
        worker_id: String,
        task_id: String,
        attempt_id: String,
        lease_id: String,
        sequence: u64,
        chunk: String,
    },
    Complete {
        namespace: String,
        version: u32,
        worker_id: String,
        task_id: String,
        attempt_id: String,
        lease_id: String,
        success: bool,
        exit_code: Option<i32>,
    },
    TargetStatus {
        namespace: String,
        version: u32,
        worker_id: String,
        task_id: String,
        attempt_id: String,
        lease_id: String,
        target_path: String,
        target_package: String,
        target_name: String,
        target_configuration: String,
        category: String,
        identifier: String,
        action: String,
        status: String,
    },
    Cancel {
        #[schemars(regex(pattern = r"^orion\.v1$"))]
        namespace: String,
        #[schemars(range(min = 1, max = 1))]
        version: u32,
        #[schemars(
            length(min = 1, max = 128),
            regex(pattern = r"^[A-Za-z0-9](?:\.?[A-Za-z0-9_-])*\.?$")
        )]
        worker_id: String,
        #[schemars(
            length(min = 1, max = 128),
            regex(pattern = r"^[A-Za-z0-9](?:\.?[A-Za-z0-9_-])*\.?$")
        )]
        task_id: String,
        #[schemars(
            length(min = 1, max = 128),
            regex(pattern = r"^[A-Za-z0-9](?:\.?[A-Za-z0-9_-])*\.?$")
        )]
        attempt_id: String,
        #[schemars(
            length(min = 1, max = 128),
            regex(pattern = r"^[A-Za-z0-9](?:\.?[A-Za-z0-9_-])*\.?$")
        )]
        lease_id: String,
    },
}

impl WsMessage {
    fn header(&self) -> SchemaVersion {
        let (namespace, version) = match self {
            Self::Register {
                namespace, version, ..
            }
            | Self::Heartbeat {
                namespace, version, ..
            }
            | Self::Task {
                namespace, version, ..
            }
            | Self::Ack {
                namespace, version, ..
            }
            | Self::Output {
                namespace, version, ..
            }
            | Self::Complete {
                namespace, version, ..
            }
            | Self::TargetStatus {
                namespace, version, ..
            }
            | Self::Cancel {
                namespace, version, ..
            } => (namespace.clone(), *version),
        };
        SchemaVersion { namespace, version }
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Register { .. } => "register",
            Self::Heartbeat { .. } => "heartbeat",
            Self::Task { .. } => "task",
            Self::Ack { .. } => "ack",
            Self::Output { .. } => "output",
            Self::Complete { .. } => "complete",
            Self::TargetStatus { .. } => "target_status",
            Self::Cancel { .. } => "cancel",
        }
    }

    pub fn validate(&self) -> Result<()> {
        validate_schema_version(&self.header())?;
        match self {
            Self::Register {
                worker_id,
                hostname,
                environment_id,
                ..
            } => {
                validate_id("worker_id", worker_id)?;
                validate_id("hostname", hostname)?;
                validate_id("environment_id", environment_id)?;
            }
            Self::Heartbeat { worker_id, .. } => {
                validate_id("worker_id", worker_id)?;
            }
            Self::Task {
                worker_id,
                environment_id,
                task_id,
                attempt_id,
                lease_id,
                targets,
                source,
                ..
            } => {
                validate_id("worker_id", worker_id)?;
                validate_id("environment_id", environment_id)?;
                validate_id("task_id", task_id)?;
                validate_id("attempt_id", attempt_id)?;
                validate_id("lease_id", lease_id)?;
                if targets.is_empty() {
                    return Err(ErrorEnvelope::new(
                        ErrorEnvelope::INVALID_REQUEST,
                        "task targets must not be empty",
                    ));
                }
                if let Some(source) = source {
                    source.validate_read()?;
                }
            }
            Self::Ack {
                worker_id,
                task_id,
                attempt_id,
                lease_id,
                ..
            } => {
                validate_id("worker_id", worker_id)?;
                validate_id("task_id", task_id)?;
                validate_id("attempt_id", attempt_id)?;
                validate_id("lease_id", lease_id)?;
            }
            Self::Output {
                worker_id,
                task_id,
                attempt_id,
                lease_id,
                sequence,
                chunk,
                ..
            } => {
                validate_id("worker_id", worker_id)?;
                validate_id("task_id", task_id)?;
                validate_id("attempt_id", attempt_id)?;
                validate_id("lease_id", lease_id)?;
                validate_sequence(*sequence)?;
                if chunk.is_empty() {
                    return Err(ErrorEnvelope::new(
                        ErrorEnvelope::INVALID_REQUEST,
                        "output chunk must not be empty",
                    ));
                }
            }
            Self::Complete {
                worker_id,
                task_id,
                attempt_id,
                lease_id,
                ..
            } => {
                validate_id("worker_id", worker_id)?;
                validate_id("task_id", task_id)?;
                validate_id("attempt_id", attempt_id)?;
                validate_id("lease_id", lease_id)?;
            }
            Self::TargetStatus {
                worker_id,
                task_id,
                attempt_id,
                lease_id,
                target_path,
                status,
                ..
            } => {
                validate_id("worker_id", worker_id)?;
                validate_id("task_id", task_id)?;
                validate_id("attempt_id", attempt_id)?;
                validate_id("lease_id", lease_id)?;
                if !target_path.starts_with("//") || target_path.contains("..") {
                    return Err(ErrorEnvelope::new(
                        ErrorEnvelope::INVALID_REQUEST,
                        "target_path is illegal",
                    ));
                }
                if !matches!(
                    status.as_str(),
                    "pending" | "running" | "success" | "failed"
                ) {
                    return Err(ErrorEnvelope::new(
                        ErrorEnvelope::INVALID_REQUEST,
                        "target status is illegal",
                    ));
                }
            }
            Self::Cancel {
                worker_id,
                task_id,
                attempt_id,
                lease_id,
                ..
            } => {
                validate_id("worker_id", worker_id)?;
                validate_id("task_id", task_id)?;
                validate_id("attempt_id", attempt_id)?;
                validate_id("lease_id", lease_id)?;
            }
        }
        Ok(())
    }
}

/// Parses a WS frame and fail-closes on unknown `type` before nested field checks.
pub fn decode_ws_message(value: &serde_json::Value) -> Result<WsMessage> {
    let type_name = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match type_name {
        "register" | "heartbeat" | "task" | "ack" | "output" | "complete" | "target_status"
        | "cancel" => {}
        "" => return Err(ErrorEnvelope::malformed("websocket type is required")),
        other => return Err(ErrorEnvelope::unknown_type(other)),
    }
    let message: WsMessage = serde_json::from_value(value.clone())
        .map_err(|err| ErrorEnvelope::malformed(err.to_string()))?;
    message.validate()?;
    Ok(message)
}
