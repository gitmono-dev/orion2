use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::{ErrorEnvelope, Result};
use crate::ids::validate_id;
use crate::sse::validate_sequence;

/// Grammar: `environment/{id}/build/{attempt}/log/{sequence}.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogObjectKey {
    pub environment_id: String,
    pub attempt_id: String,
    pub sequence: u64,
}

impl LogObjectKey {
    pub fn parse(key: &str) -> Result<Self> {
        if key.starts_with('/') || key.contains('\\') || key.contains("//") || key.contains("..") {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::ILLEGAL_OBJECT_KEY,
                "object key must not contain traversal or absolute prefixes",
            ));
        }
        let parts: Vec<&str> = key.split('/').collect();
        if parts.len() != 6 || parts[0] != "environment" || parts[2] != "build" || parts[4] != "log"
        {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::ILLEGAL_OBJECT_KEY,
                "object key must match environment/{id}/build/{attempt}/log/{sequence}.json",
            ));
        }
        let file = parts[5];
        let Some(sequence_str) = file.strip_suffix(".json") else {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::ILLEGAL_OBJECT_KEY,
                "log object key must end with .json",
            ));
        };
        if sequence_str.is_empty()
            || sequence_str.starts_with('0')
            || !sequence_str.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::ILLEGAL_OBJECT_KEY,
                "log sequence file name is illegal",
            ));
        }
        let sequence = sequence_str.parse::<u64>().map_err(|_| {
            ErrorEnvelope::new(ErrorEnvelope::ILLEGAL_OBJECT_KEY, "illegal log sequence")
        })?;
        validate_sequence(sequence)?;
        validate_id("environment_id", parts[1])?;
        validate_id("attempt_id", parts[3])?;
        Ok(Self {
            environment_id: parts[1].to_owned(),
            attempt_id: parts[3].to_owned(),
            sequence,
        })
    }

    pub fn to_key(&self) -> String {
        format!(
            "environment/{}/build/{}/log/{}.json",
            self.environment_id, self.attempt_id, self.sequence
        )
    }

    pub fn validate_environment_boundary(&self, expected_environment_id: &str) -> Result<()> {
        validate_id("expected_environment_id", expected_environment_id)?;
        if self.environment_id != expected_environment_id {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::ENVIRONMENT_BOUNDARY,
                "object key environment_id does not match the caller environment",
            ));
        }
        Ok(())
    }
}

/// Grammar: `environment/{environment_id}/build/{attempt_id}/log/manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogManifestObjectKey {
    pub environment_id: String,
    pub attempt_id: String,
}

impl LogManifestObjectKey {
    pub fn parse(key: &str) -> Result<Self> {
        if key.starts_with('/') || key.contains('\\') || key.contains("//") || key.contains("..") {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::ILLEGAL_OBJECT_KEY,
                "object key must not contain traversal or absolute prefixes",
            ));
        }
        let parts: Vec<&str> = key.split('/').collect();
        if parts.len() != 6
            || parts[0] != "environment"
            || parts[2] != "build"
            || parts[4] != "log"
            || parts[5] != "manifest.json"
        {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::ILLEGAL_OBJECT_KEY,
                "object key must match environment/{id}/build/{attempt}/log/manifest.json",
            ));
        }
        validate_id("environment_id", parts[1])?;
        validate_id("attempt_id", parts[3])?;
        Ok(Self {
            environment_id: parts[1].to_owned(),
            attempt_id: parts[3].to_owned(),
        })
    }

    pub fn to_key(&self) -> String {
        format!(
            "environment/{}/build/{}/log/manifest.json",
            self.environment_id, self.attempt_id
        )
    }

    pub fn validate_environment_boundary(&self, expected_environment_id: &str) -> Result<()> {
        validate_id("expected_environment_id", expected_environment_id)?;
        if self.environment_id != expected_environment_id {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::ENVIRONMENT_BOUNDARY,
                "object key environment_id does not match the caller environment",
            ));
        }
        Ok(())
    }
}

/// Compact manifest object body. Does not embed chunk key lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogManifest {
    pub namespace: String,
    pub version: u32,
    pub environment_id: String,
    pub attempt_id: String,
    #[schemars(range(min = 1))]
    pub last_sequence: u64,
}

impl LogManifest {
    pub fn validate(&self) -> Result<()> {
        crate::schema::validate_schema_version(&crate::schema::SchemaVersion {
            namespace: self.namespace.clone(),
            version: self.version,
        })?;
        validate_id("environment_id", &self.environment_id)?;
        validate_id("attempt_id", &self.attempt_id)?;
        validate_sequence(self.last_sequence)?;
        Ok(())
    }
}

/// Grammar: `environment/{environment_id}/image/{image_id}/sha256/{hex64}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ImageObjectKey {
    pub environment_id: String,
    pub image_id: String,
    pub digest_hex: String,
}

impl ImageObjectKey {
    pub fn parse(key: &str) -> Result<Self> {
        if key.starts_with('/') || key.contains('\\') || key.contains("//") || key.contains("..") {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::ILLEGAL_OBJECT_KEY,
                "object key must not contain traversal or absolute prefixes",
            ));
        }
        let parts: Vec<&str> = key.split('/').collect();
        if parts.len() != 6
            || parts[0] != "environment"
            || parts[2] != "image"
            || parts[4] != "sha256"
        {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::ILLEGAL_OBJECT_KEY,
                "object key must match environment/{id}/image/{image_id}/sha256/{hex64}",
            ));
        }
        let digest_hex = parts[5];
        if digest_hex.len() != 64
            || !digest_hex
                .chars()
                .all(|c| matches!(c, '0'..='9' | 'a'..='f'))
        {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::ILLEGAL_OBJECT_KEY,
                "image digest hex must be 64 lowercase hex characters",
            ));
        }
        validate_id("environment_id", parts[1])?;
        validate_id("image_id", parts[3])?;
        Ok(Self {
            environment_id: parts[1].to_owned(),
            image_id: parts[3].to_owned(),
            digest_hex: digest_hex.to_owned(),
        })
    }

    pub fn to_key(&self) -> String {
        format!(
            "environment/{}/image/{}/sha256/{}",
            self.environment_id, self.image_id, self.digest_hex
        )
    }

    pub fn digest(&self) -> String {
        format!("sha256:{}", self.digest_hex)
    }

    pub fn validate_environment_boundary(&self, expected_environment_id: &str) -> Result<()> {
        validate_id("expected_environment_id", expected_environment_id)?;
        if self.environment_id != expected_environment_id {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::ENVIRONMENT_BOUNDARY,
                "object key environment_id does not match the caller environment",
            ));
        }
        Ok(())
    }
}
