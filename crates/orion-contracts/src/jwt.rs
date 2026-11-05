use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::{ErrorEnvelope, Result};
use crate::ids::validate_id;

/// Frozen service-JWT claims. Compact JWS transport is out of scope for PT01-02.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JwtClaims {
    pub iss: String,
    pub aud: Vec<String>,
    pub sub: String,
    pub environment_id: String,
    pub scope: String,
    pub exp: i64,
    pub nbf: i64,
    pub jti: String,
}

/// Fail-closed policy for short-lived test/service JWTs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JwtPolicy {
    pub iss: &'static str,
    pub aud: &'static str,
    pub allowed_scopes: &'static [&'static str],
    pub max_ttl_secs: i64,
}

/// Test-only issuer/audience/scope. Not a production signing configuration.
pub const TEST_JWT_POLICY: JwtPolicy = JwtPolicy {
    iss: "https://orion.test/issuer",
    aud: "orion.v1.scheduler",
    allowed_scopes: &["runner.dispatch"],
    max_ttl_secs: 900,
};

/// Server policy for protected HTTP routes. Each route still checks its own scope.
pub const SERVER_HTTP_JWT_POLICY: JwtPolicy = JwtPolicy {
    iss: "https://orion.test/issuer",
    aud: "orion.v1.server",
    allowed_scopes: &["task.write", "task.read", "log.read"],
    max_ttl_secs: 900,
};

/// Server policy for the worker WebSocket `GET /v1/workers`.
pub const SERVER_RUNNER_JWT_POLICY: JwtPolicy = JwtPolicy {
    iss: "https://orion.test/issuer",
    aud: "orion.v1.server",
    allowed_scopes: &["runner.connect"],
    max_ttl_secs: 900,
};

impl JwtClaims {
    pub fn example(now: i64) -> Self {
        Self {
            iss: TEST_JWT_POLICY.iss.to_owned(),
            aud: vec![TEST_JWT_POLICY.aud.to_owned()],
            sub: "runner:worker01".to_owned(),
            environment_id: "env01".to_owned(),
            scope: "runner.dispatch".to_owned(),
            nbf: now,
            exp: now + 60,
            jti: "jti01".to_owned(),
        }
    }

    pub fn validate(&self, now: i64, policy: &JwtPolicy) -> Result<()> {
        if self.iss != policy.iss {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_JWT,
                "jwt iss does not match policy",
            ));
        }
        if !self.aud.iter().any(|aud| aud == policy.aud) {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_JWT,
                "jwt aud does not match policy",
            ));
        }
        if !policy
            .allowed_scopes
            .iter()
            .any(|scope| *scope == self.scope)
        {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_JWT,
                "jwt scope is not allowed",
            ));
        }
        validate_id("environment_id", &self.environment_id)?;
        validate_id("jti", &self.jti)?;
        if self.sub.is_empty() || self.sub.len() > 128 || self.sub.contains("..") {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_JWT,
                "jwt sub is illegal",
            ));
        }
        if self.nbf > now {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_JWT,
                "jwt is not valid yet",
            ));
        }
        if self.exp <= now {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_JWT,
                "jwt has expired",
            ));
        }
        let ttl = self.exp.saturating_sub(self.nbf);
        if ttl <= 0 || ttl > policy.max_ttl_secs {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_JWT,
                "jwt ttl is not a short-lived service token",
            ));
        }
        Ok(())
    }
}
