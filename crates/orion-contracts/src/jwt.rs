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

pub const SERVER_HTTP_JWT_POLICY: JwtPolicy = JwtPolicy {
    iss: "https://orion.test/issuer",
    aud: "orion.v1.server",
    allowed_scopes: &["task.write", "task.read", "log.read"],
    max_ttl_secs: 900,
};

pub const SERVER_RUNNER_JWT_POLICY: JwtPolicy = JwtPolicy {
    iss: "https://orion.test/issuer",
    aud: "orion.v1.server",
    allowed_scopes: &["runner.connect"],
    max_ttl_secs: 900,
};

#[derive(Clone, PartialEq, Eq)]
pub struct OwnedJwtKey {
    pub id: String,
    pub secret: String,
}

#[derive(Clone, PartialEq, Eq)]
pub struct OwnedJwtKeyRing {
    pub current: OwnedJwtKey,
    pub previous: Option<OwnedJwtKey>,
}

impl OwnedJwtKeyRing {
    pub fn decoding_secret(&self, key_id: Option<&str>) -> Option<&str> {
        match key_id {
            None => Some(&self.current.secret),
            Some(id) if id == self.current.id => Some(&self.current.secret),
            Some(id) => self
                .previous
                .as_ref()
                .filter(|previous| previous.id == id)
                .map(|previous| previous.secret.as_str()),
        }
    }
}

impl std::fmt::Debug for OwnedJwtKeyRing {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OwnedJwtKeyRing")
            .field("current_key_id", &self.current.id)
            .field(
                "previous_key_id",
                &self.previous.as_ref().map(|previous| &previous.id),
            )
            .field("secrets", &"***")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedJwtPolicy {
    pub iss: String,
    pub aud: String,
    pub allowed_scopes: Vec<String>,
    pub max_ttl_secs: i64,
}

impl From<&JwtPolicy> for OwnedJwtPolicy {
    fn from(policy: &JwtPolicy) -> Self {
        Self {
            iss: policy.iss.to_owned(),
            aud: policy.aud.to_owned(),
            allowed_scopes: policy
                .allowed_scopes
                .iter()
                .map(|scope| (*scope).to_owned())
                .collect(),
            max_ttl_secs: policy.max_ttl_secs,
        }
    }
}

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
        self.validate_parts(
            now,
            policy.iss,
            policy.aud,
            policy.allowed_scopes.iter().copied(),
            policy.max_ttl_secs,
        )
    }

    pub fn validate_owned(&self, now: i64, policy: &OwnedJwtPolicy) -> Result<()> {
        self.validate_parts(
            now,
            &policy.iss,
            &policy.aud,
            policy.allowed_scopes.iter().map(String::as_str),
            policy.max_ttl_secs,
        )
    }

    fn validate_parts<'a>(
        &self,
        now: i64,
        issuer: &str,
        audience: &str,
        allowed_scopes: impl IntoIterator<Item = &'a str>,
        max_ttl_secs: i64,
    ) -> Result<()> {
        if self.iss != issuer {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_JWT,
                "jwt iss does not match policy",
            ));
        }
        if !self.aud.iter().any(|aud| aud == audience) {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_JWT,
                "jwt aud does not match policy",
            ));
        }
        if !allowed_scopes.into_iter().any(|scope| scope == self.scope) {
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
        if ttl <= 0 || ttl > max_ttl_secs {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_JWT,
                "jwt ttl is not a short-lived service token",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{JwtClaims, OwnedJwtPolicy, SERVER_HTTP_JWT_POLICY};

    #[test]
    fn prd19_owned_policy_keeps_static_behavior_and_rejects_wrong_trust() {
        let policy = OwnedJwtPolicy {
            iss: "https://orion.staging.test/issuer".to_owned(),
            aud: "orion.v1.staging.server".to_owned(),
            allowed_scopes: vec!["task.read".to_owned()],
            max_ttl_secs: 900,
        };
        let mut claims = JwtClaims::example(100);
        claims.iss = policy.iss.clone();
        claims.aud = vec![policy.aud.clone()];
        claims.scope = "task.read".to_owned();
        assert!(claims.validate_owned(100, &policy).is_ok());
        assert!(claims.validate(100, &SERVER_HTTP_JWT_POLICY).is_err());
        for (issuer, audience, scope, expiry) in [
            (
                "https://orion.test/issuer",
                policy.aud.as_str(),
                "task.read",
                160,
            ),
            (policy.iss.as_str(), "orion.v1.server", "task.read", 160),
            (
                policy.iss.as_str(),
                policy.aud.as_str(),
                "runner.connect",
                160,
            ),
            (policy.iss.as_str(), policy.aud.as_str(), "task.read", 100),
        ] {
            claims.iss = issuer.to_owned();
            claims.aud = vec![audience.to_owned()];
            claims.scope = scope.to_owned();
            claims.exp = expiry;
            assert!(claims.validate_owned(100, &policy).is_err());
        }
        claims = JwtClaims::example(100);
        claims.iss = SERVER_HTTP_JWT_POLICY.iss.to_owned();
        claims.aud = vec![SERVER_HTTP_JWT_POLICY.aud.to_owned()];
        claims.scope = "task.read".to_owned();
        assert!(claims.validate(100, &SERVER_HTTP_JWT_POLICY).is_ok());
    }

    #[test]
    fn prd52_key_ring_selects_only_current_and_previous() {
        let ring = super::OwnedJwtKeyRing {
            current: super::OwnedJwtKey {
                id: "current".to_owned(),
                secret: "current-secret".to_owned(),
            },
            previous: Some(super::OwnedJwtKey {
                id: "previous".to_owned(),
                secret: "previous-secret".to_owned(),
            }),
        };
        assert_eq!(ring.decoding_secret(None), Some("current-secret"));
        assert_eq!(
            ring.decoding_secret(Some("current")),
            Some("current-secret")
        );
        assert_eq!(
            ring.decoding_secret(Some("previous")),
            Some("previous-secret")
        );
        assert_eq!(ring.decoding_secret(Some("unknown")), None);
        assert!(!format!("{ring:?}").contains("previous-secret"));
    }
}
