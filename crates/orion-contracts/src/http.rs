use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::{ErrorEnvelope, Result};
use crate::ids::{
    validate_commit_sha, validate_id, validate_ref_name, validate_repo_path, validate_target,
};
use crate::schema::{
    ORION_V1_NAMESPACE, ORION_V1_SCHEMA_VERSION, SchemaVersion, schema_version,
    validate_schema_version,
};

/// Frozen source coordinate bound to a task (`orion.v1`).
///
/// Runtime `validate()` additionally enforces UTF-8 byte length `<= 256` on `ref_name`,
/// forbids `..` traversal in `repo_path`/`cl_link`/`ref_name`, and forbids whitespace,
/// control characters, `\\`, or a leading `-` in `ref_name`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskSourceRef {
    #[schemars(
        length(min = 1, max = 512),
        regex(pattern = r"^/[A-Za-z0-9._/-]{0,511}$")
    )]
    pub repo_path: String,
    #[schemars(regex(pattern = r"^([0-9a-f]{40}|[0-9a-f]{64})$"))]
    pub commit_sha: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(
        length(min = 1, max = 128),
        regex(pattern = r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$")
    )]
    pub cl_link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(
        length(min = 1, max = 256),
        regex(pattern = r"^[^-\s\\][^\s\\]{0,255}$")
    )]
    pub ref_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub head_revision: Option<i64>,
}

impl TaskSourceRef {
    /// Strict validation for all new task submissions (`POST /v1/tasks`, webhook ingress).
    /// Requires `head_revision >= Some(1)` whenever `cl_link.is_some()`, and `head_revision == None`
    /// whenever `cl_link.is_none()`.
    pub fn validate(&self) -> Result<()> {
        self.validate_read()?;
        if self.cl_link.is_some() && self.head_revision.is_none() {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "head_revision is required and must be >= 1 when cl_link is set",
            ));
        }
        Ok(())
    }

    /// Read/dispatch validation for persisted tasks (`GET /v1/tasks`, `GET /v1/tasks/{task_id}`,
    /// and `WsMessage::Task`). Enforces all field formats, `head_revision >= 1` when present,
    /// and forbids `head_revision` without `cl_link`, while allowing upgraded pre-0004 historical
    /// CL rows whose `head_revision` is `None`.
    pub fn validate_read(&self) -> Result<()> {
        validate_repo_path(&self.repo_path)?;
        validate_commit_sha(&self.commit_sha)?;
        if let Some(cl_link) = &self.cl_link {
            validate_id("cl_link", cl_link)?;
        } else if self.head_revision.is_some() {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "head_revision is only allowed when cl_link is set",
            ));
        }
        if let Some(head_revision) = self.head_revision
            && head_revision < 1
        {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "head_revision must be >= 1 when cl_link is set",
            ));
        }
        if let Some(ref_name) = &self.ref_name {
            validate_ref_name(ref_name)?;
        }
        Ok(())
    }
}

/// An absent operation is the original build protocol. Omit it on legacy build frames.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum TaskOperation {
    #[default]
    Build,
    Test,
}

impl TaskOperation {
    pub fn is_build(&self) -> bool {
        matches!(self, Self::Build)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::Test => "test",
        }
    }
}

/// `POST /v1/tasks` request body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskCreateRequest {
    pub namespace: String,
    pub version: u32,
    pub environment_id: String,
    #[schemars(length(min = 1))]
    pub targets: Vec<String>,
    #[serde(default, skip_serializing_if = "TaskOperation::is_build")]
    pub operation: TaskOperation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<TaskSourceRef>,
}

impl TaskCreateRequest {
    pub fn example() -> Self {
        Self {
            namespace: ORION_V1_NAMESPACE.to_owned(),
            version: ORION_V1_SCHEMA_VERSION,
            environment_id: "env01".to_owned(),
            operation: TaskOperation::Build,
            targets: vec!["//app:server".to_owned()],
            source: None,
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
        if let Some(source) = &self.source {
            source.validate()?;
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

fn require_schema(namespace: &str, version: u32) -> Result<()> {
    validate_schema_version(&SchemaVersion {
        namespace: namespace.to_owned(),
        version,
    })
}

fn require_timestamp(field: &str, value: &str) -> Result<()> {
    if value.len() < 20 || !value.contains('T') {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            format!("{field} must be an RFC3339 timestamp"),
        ));
    }
    Ok(())
}

/// `GET /v1/health` response body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HealthResponse {
    pub namespace: String,
    pub version: u32,
    pub status: String,
}

impl HealthResponse {
    pub fn ok() -> Self {
        let version = schema_version();
        Self {
            namespace: version.namespace,
            version: version.version,
            status: "ok".to_owned(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        require_schema(&self.namespace, self.version)?;
        if self.status != "ok" {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "health status must be 'ok'",
            ));
        }
        Ok(())
    }
}

/// `GET /v1/ready` response body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadyResponse {
    pub namespace: String,
    pub version: u32,
    pub status: String,
}

impl ReadyResponse {
    pub fn ready() -> Self {
        Self::with_status("ready")
    }

    pub fn unavailable() -> Self {
        Self::with_status("unavailable")
    }

    fn with_status(status: &str) -> Self {
        let version = schema_version();
        Self {
            namespace: version.namespace,
            version: version.version,
            status: status.to_owned(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        require_schema(&self.namespace, self.version)?;
        if self.status != "ready" && self.status != "unavailable" {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "readiness status must be 'ready' or 'unavailable'",
            ));
        }
        Ok(())
    }
}

/// `GET /v1/tasks/{task_id}` response body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskGetResponse {
    pub namespace: String,
    pub version: u32,
    pub task_id: String,
    pub attempt_id: String,
    pub status: String,
    pub targets: Vec<String>,
    #[serde(default, skip_serializing_if = "TaskOperation::is_build")]
    pub operation: TaskOperation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<TaskSourceRef>,
    pub created_at: String,
    pub updated_at: String,
}

impl TaskGetResponse {
    pub fn validate(&self) -> Result<()> {
        require_schema(&self.namespace, self.version)?;
        validate_id("task_id", &self.task_id)?;
        validate_id("attempt_id", &self.attempt_id)?;
        if self.status.is_empty() {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "task status must not be empty",
            ));
        }
        if self.targets.is_empty() {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "targets must not be empty",
            ));
        }
        for target in &self.targets {
            validate_target(target)?;
        }
        if let Some(source) = &self.source {
            source.validate_read()?;
        }
        require_timestamp("created_at", &self.created_at)?;
        require_timestamp("updated_at", &self.updated_at)?;
        Ok(())
    }
}

/// One row of `GET /v1/tasks`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskSummaryItem {
    pub namespace: String,
    pub version: u32,
    pub task_id: String,
    pub attempt_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_attempt_id: Option<String>,
    pub status: String,
    pub targets: Vec<String>,
    #[serde(default, skip_serializing_if = "TaskOperation::is_build")]
    pub operation: TaskOperation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<TaskSourceRef>,
    pub created_at: String,
    pub updated_at: String,
}

impl TaskSummaryItem {
    pub fn validate(&self) -> Result<()> {
        require_schema(&self.namespace, self.version)?;
        validate_id("task_id", &self.task_id)?;
        validate_id("attempt_id", &self.attempt_id)?;
        if let Some(matched_attempt_id) = &self.matched_attempt_id {
            validate_id("matched_attempt_id", matched_attempt_id)?;
        }
        if self.status.is_empty() {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "task status must not be empty",
            ));
        }
        if self.targets.is_empty() {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "targets must not be empty",
            ));
        }
        for target in &self.targets {
            validate_target(target)?;
        }
        if let Some(source) = &self.source {
            source.validate_read()?;
        }
        require_timestamp("created_at", &self.created_at)?;
        require_timestamp("updated_at", &self.updated_at)?;
        Ok(())
    }
}

/// `GET /v1/tasks` response body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskListResponse {
    pub namespace: String,
    pub version: u32,
    pub items: Vec<TaskSummaryItem>,
    pub next_cursor: Option<String>,
}

impl TaskListResponse {
    pub fn validate(&self) -> Result<()> {
        require_schema(&self.namespace, self.version)?;
        for item in &self.items {
            item.validate()?;
        }
        if let Some(cursor) = &self.next_cursor
            && cursor.is_empty()
        {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "next_cursor must not be empty",
            ));
        }
        Ok(())
    }
}

/// `POST /v1/tasks/{task_id}/retry` request body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RetryRequest {
    pub namespace: String,
    pub version: u32,
}

impl RetryRequest {
    pub fn example() -> Self {
        Self {
            namespace: ORION_V1_NAMESPACE.to_owned(),
            version: ORION_V1_SCHEMA_VERSION,
        }
    }

    pub fn validate(&self) -> Result<()> {
        require_schema(&self.namespace, self.version)
    }
}

/// `POST /v1/tasks/{task_id}/retry` success response body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RetryResponse {
    pub namespace: String,
    pub version: u32,
    pub task_id: String,
    pub attempt_id: String,
    pub status: String,
}

impl RetryResponse {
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
        require_schema(&self.namespace, self.version)?;
        validate_id("task_id", &self.task_id)?;
        validate_id("attempt_id", &self.attempt_id)?;
        if self.status != "accepted" {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "retry status must be 'accepted'",
            ));
        }
        Ok(())
    }
}

/// `POST /v1/tasks/{task_id}/cancel` success response body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskCancelResponse {
    #[schemars(regex(pattern = r"^orion\.v1$"))]
    pub namespace: String,
    #[schemars(range(min = 1, max = 1))]
    pub version: u32,
    #[schemars(
        length(min = 1, max = 128),
        regex(pattern = r"^[A-Za-z0-9](?:\.?[A-Za-z0-9_-])*\.?$")
    )]
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(
        length(min = 1, max = 128),
        regex(pattern = r"^[A-Za-z0-9](?:\.?[A-Za-z0-9_-])*\.?$")
    )]
    pub attempt_id: Option<String>,
    #[schemars(regex(pattern = r"^cancelled$"))]
    pub status: String,
}

impl TaskCancelResponse {
    pub fn cancelled(task_id: impl Into<String>, attempt_id: Option<String>) -> Self {
        let version = schema_version();
        Self {
            namespace: version.namespace,
            version: version.version,
            task_id: task_id.into(),
            attempt_id,
            status: "cancelled".to_owned(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        require_schema(&self.namespace, self.version)?;
        validate_id("task_id", &self.task_id)?;
        if let Some(attempt_id) = &self.attempt_id {
            validate_id("attempt_id", attempt_id)?;
        }
        if self.status != "cancelled" {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "task cancel status must be 'cancelled'",
            ));
        }
        Ok(())
    }
}

/// One row of `GET /v1/attempts/{attempt_id}/targets`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TargetStatusItem {
    pub namespace: String,
    pub version: u32,
    pub status_id: String,
    pub attempt_id: String,
    pub task_id: String,
    pub target_path: String,
    pub target_package: String,
    pub target_name: String,
    pub target_configuration: String,
    pub category: String,
    pub identifier: String,
    pub action: String,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
}

impl TargetStatusItem {
    pub fn validate(&self) -> Result<()> {
        require_schema(&self.namespace, self.version)?;
        validate_id("status_id", &self.status_id)?;
        validate_id("attempt_id", &self.attempt_id)?;
        validate_id("task_id", &self.task_id)?;
        validate_target(&self.target_path)?;
        if !matches!(
            self.status.as_str(),
            "pending" | "running" | "success" | "failed"
        ) {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "target status is illegal",
            ));
        }
        require_timestamp("created_at", &self.created_at)?;
        require_timestamp("updated_at", &self.updated_at)?;
        Ok(())
    }
}

/// `GET /v1/attempts/{attempt_id}/targets` response body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TargetStatusListResponse {
    pub namespace: String,
    pub version: u32,
    pub items: Vec<TargetStatusItem>,
    pub next_cursor: Option<String>,
}

impl TargetStatusListResponse {
    pub fn validate(&self) -> Result<()> {
        require_schema(&self.namespace, self.version)?;
        for item in &self.items {
            item.validate()?;
        }
        if let Some(cursor) = &self.next_cursor
            && cursor.is_empty()
        {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "next_cursor must not be empty",
            ));
        }
        Ok(())
    }
}

/// One row of `GET /v1/workers/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerSessionItem {
    pub namespace: String,
    pub version: u32,
    pub session_id: String,
    pub worker_id: String,
    pub hostname: String,
    pub status: String,
    pub connected: bool,
    pub last_seen_at: String,
    pub connected_at: String,
}

impl WorkerSessionItem {
    pub fn validate(&self) -> Result<()> {
        require_schema(&self.namespace, self.version)?;
        validate_id("session_id", &self.session_id)?;
        validate_id("worker_id", &self.worker_id)?;
        validate_id("hostname", &self.hostname)?;
        if !matches!(
            self.status.as_str(),
            "connected" | "disconnected" | "revoked"
        ) {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "worker session status is illegal",
            ));
        }
        require_timestamp("last_seen_at", &self.last_seen_at)?;
        require_timestamp("connected_at", &self.connected_at)?;
        Ok(())
    }
}

/// `GET /v1/workers/status` response body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerSessionListResponse {
    pub namespace: String,
    pub version: u32,
    pub items: Vec<WorkerSessionItem>,
    pub next_cursor: Option<String>,
}

impl WorkerSessionListResponse {
    pub fn validate(&self) -> Result<()> {
        require_schema(&self.namespace, self.version)?;
        for item in &self.items {
            item.validate()?;
        }
        if let Some(cursor) = &self.next_cursor
            && cursor.is_empty()
        {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "next_cursor must not be empty",
            ));
        }
        Ok(())
    }
}
