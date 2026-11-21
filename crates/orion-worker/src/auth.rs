use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use orion_contracts::{JwtClaims, OwnedJwtPolicy, SERVER_RUNNER_JWT_POLICY};
use thiserror::Error;
use uuid::Uuid;

use crate::config::WorkerConfig;

pub const MAX_JWT_FILE_BYTES: usize = 16 * 1024;
pub const MIN_HMAC_SECRET_BYTES: usize = 32;

#[derive(Error, Clone, PartialEq, Eq)]
pub enum AuthError {
    #[error("invalid credential configuration: {0}")]
    InvalidConfiguration(&'static str),
    #[error("worker credential unavailable or expired: {0}")]
    CredentialUnavailableOrExpired(&'static str),
}

impl fmt::Debug for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfiguration(reason) => {
                write!(f, "AuthError::InvalidConfiguration({reason:?})")
            }
            Self::CredentialUnavailableOrExpired(reason) => {
                write!(f, "AuthError::CredentialUnavailableOrExpired({reason:?})")
            }
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ActiveCredential {
    token: String,
    pub nbf: i64,
    pub exp: i64,
}

impl ActiveCredential {
    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn renewal_deadline(&self, margin_secs: u64) -> i64 {
        self.exp
            .saturating_sub(i64::try_from(margin_secs).unwrap_or(i64::MAX))
    }
}

impl fmt::Debug for ActiveCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ActiveCredential")
            .field("token", &"[REDACTED]")
            .field("nbf", &self.nbf)
            .field("exp", &self.exp)
            .finish()
    }
}

#[derive(Clone)]
enum CredentialMode {
    JwtFile(PathBuf),
    LocalSigning {
        secret_file: PathBuf,
        ttl_secs: i64,
        key_id: Option<String>,
    },
}

#[derive(Clone)]
pub struct CredentialProvider {
    worker_id: String,
    environment_id: String,
    policy: OwnedJwtPolicy,
    mode: CredentialMode,
}

impl fmt::Debug for CredentialProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mode_label = match &self.mode {
            CredentialMode::JwtFile(_) => "JwtFile([REDACTED])",
            CredentialMode::LocalSigning { .. } => "LocalSigning([REDACTED])",
        };
        f.debug_struct("CredentialProvider")
            .field("worker_id", &self.worker_id)
            .field("environment_id", &self.environment_id)
            .field("issuer", &self.policy.iss)
            .field("audience", &self.policy.aud)
            .field("mode", &mode_label)
            .finish()
    }
}

impl CredentialProvider {
    pub fn from_config(config: &WorkerConfig) -> Result<Self, AuthError> {
        let has_jwt_file = config.jwt_file.is_some();
        let has_local_flag = config.local_signing;
        let has_secret_file = config.jwt_hmac_secret_file.is_some();

        let mode = match (has_jwt_file, has_local_flag, has_secret_file) {
            (true, false, false) => {
                let Some(path) = config.jwt_file.clone() else {
                    return Err(AuthError::InvalidConfiguration("missing jwt file path"));
                };
                CredentialMode::JwtFile(path)
            }
            (false, true, true) => {
                let Some(secret_file) = config.jwt_hmac_secret_file.clone() else {
                    return Err(AuthError::InvalidConfiguration(
                        "missing jwt hmac secret file path",
                    ));
                };
                let ttl_secs = i64::try_from(config.jwt_ttl_secs).map_err(|_| {
                    AuthError::InvalidConfiguration("jwt ttl exceeds supported range")
                })?;
                if ttl_secs <= 0 || ttl_secs > SERVER_RUNNER_JWT_POLICY.max_ttl_secs {
                    return Err(AuthError::InvalidConfiguration(
                        "jwt ttl must be between 1 and 900 seconds",
                    ));
                }
                CredentialMode::LocalSigning {
                    secret_file,
                    ttl_secs,
                    key_id: config.jwt_current_key_id.clone(),
                }
            }
            (true, true, _) | (true, _, true) => {
                return Err(AuthError::InvalidConfiguration(
                    "both JWT file mode and local signing mode cannot be configured simultaneously",
                ));
            }
            (false, true, false) => {
                return Err(AuthError::InvalidConfiguration(
                    "ORION_WORKER_LOCAL_SIGNING=1 requires ORION_WORKER_JWT_HMAC_SECRET_FILE",
                ));
            }
            (false, false, true) => {
                return Err(AuthError::InvalidConfiguration(
                    "ORION_WORKER_JWT_HMAC_SECRET_FILE requires ORION_WORKER_LOCAL_SIGNING=1",
                ));
            }
            (false, false, false) => {
                return Err(AuthError::InvalidConfiguration(
                    "either ORION_WORKER_JWT_FILE or ORION_WORKER_LOCAL_SIGNING=1 + ORION_WORKER_JWT_HMAC_SECRET_FILE must be configured",
                ));
            }
        };

        let policy = OwnedJwtPolicy {
            iss: config.jwt_issuer.clone(),
            aud: config.jwt_audience.clone(),
            allowed_scopes: SERVER_RUNNER_JWT_POLICY
                .allowed_scopes
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            max_ttl_secs: SERVER_RUNNER_JWT_POLICY.max_ttl_secs,
        };

        Ok(Self {
            worker_id: config.worker_id.clone(),
            environment_id: config.environment_id.clone(),
            policy,
            mode,
        })
    }

    pub fn policy(&self) -> &OwnedJwtPolicy {
        &self.policy
    }

    pub fn load_credential(&self) -> Result<ActiveCredential, AuthError> {
        let now = current_unix_secs()?;
        self.load_credential_at(now)
    }

    pub fn load_credential_at(&self, now: i64) -> Result<ActiveCredential, AuthError> {
        match &self.mode {
            CredentialMode::JwtFile(path) => self.load_from_jwt_file(path, now),
            CredentialMode::LocalSigning {
                secret_file,
                ttl_secs,
                key_id,
            } => self.sign_local_jwt(secret_file, *ttl_secs, key_id.as_deref(), now),
        }
    }

    fn load_from_jwt_file(&self, path: &Path, now: i64) -> Result<ActiveCredential, AuthError> {
        let raw = read_bounded_utf8_file(path, MAX_JWT_FILE_BYTES)?;
        let token = raw.trim();
        if token.is_empty() {
            return Err(AuthError::CredentialUnavailableOrExpired(
                "jwt file is empty",
            ));
        }
        let claims = parse_jwt_payload_claims(token)?;
        self.verify_claims(&claims, now)?;
        Ok(ActiveCredential {
            token: token.to_owned(),
            nbf: claims.nbf,
            exp: claims.exp,
        })
    }

    fn sign_local_jwt(
        &self,
        secret_file: &Path,
        ttl_secs: i64,
        key_id: Option<&str>,
        now: i64,
    ) -> Result<ActiveCredential, AuthError> {
        let mut secret = read_bounded_utf8_file(secret_file, MAX_JWT_FILE_BYTES)?;
        while matches!(secret.chars().last(), Some('\n' | '\r')) {
            secret.pop();
        }
        if secret.contains('\n') || secret.contains('\r') || secret.len() < MIN_HMAC_SECRET_BYTES {
            return Err(AuthError::CredentialUnavailableOrExpired(
                "hmac secret file is malformed or shorter than 32 bytes",
            ));
        }

        let claims = JwtClaims {
            iss: self.policy.iss.clone(),
            aud: vec![self.policy.aud.clone()],
            sub: self.worker_id.clone(),
            environment_id: self.environment_id.clone(),
            scope: "runner.connect".to_owned(),
            nbf: now,
            exp: now.saturating_add(ttl_secs),
            jti: format!("jti-{}", Uuid::new_v4().simple()),
        };
        self.verify_claims(&claims, now)?;

        let mut header = Header::new(Algorithm::HS256);
        header.kid = key_id.map(str::to_owned);
        let token = encode(
            &header,
            &claims,
            &EncodingKey::from_secret(secret.as_bytes()),
        )
        .map_err(|_| AuthError::CredentialUnavailableOrExpired("failed to sign local HS256 jwt"))?;

        Ok(ActiveCredential {
            token,
            nbf: claims.nbf,
            exp: claims.exp,
        })
    }

    fn verify_claims(&self, claims: &JwtClaims, now: i64) -> Result<(), AuthError> {
        if claims.sub != self.worker_id {
            return Err(AuthError::CredentialUnavailableOrExpired(
                "jwt sub does not match worker_id",
            ));
        }
        if claims.environment_id != self.environment_id {
            return Err(AuthError::CredentialUnavailableOrExpired(
                "jwt environment_id does not match worker configuration",
            ));
        }
        claims.validate_owned(now, &self.policy).map_err(|_| {
            AuthError::CredentialUnavailableOrExpired("jwt failed policy validation or is expired")
        })?;
        Ok(())
    }
}

fn current_unix_secs() -> Result<i64, AuthError> {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| AuthError::CredentialUnavailableOrExpired("system clock before unix epoch"))?;
    i64::try_from(dur.as_secs())
        .map_err(|_| AuthError::CredentialUnavailableOrExpired("system clock overflow"))
}

fn read_bounded_utf8_file(path: &Path, max_bytes: usize) -> Result<String, AuthError> {
    let file = File::open(path).map_err(|_| {
        AuthError::CredentialUnavailableOrExpired("credential file cannot be opened")
    })?;
    let mut buf = Vec::new();
    let limit = u64::try_from(max_bytes)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|_| AuthError::CredentialUnavailableOrExpired("credential file cannot be read"))?;
    if buf.is_empty() {
        return Err(AuthError::CredentialUnavailableOrExpired(
            "credential file is empty",
        ));
    }
    if buf.len() > max_bytes {
        return Err(AuthError::CredentialUnavailableOrExpired(
            "credential file exceeds 16 KiB limit",
        ));
    }
    String::from_utf8(buf).map_err(|_| {
        AuthError::CredentialUnavailableOrExpired("credential file is not valid UTF-8")
    })
}

fn parse_jwt_payload_claims(token: &str) -> Result<JwtClaims, AuthError> {
    let mut parts = token.split('.');
    let Some(header_b64) = parts.next() else {
        return Err(AuthError::CredentialUnavailableOrExpired(
            "malformed jwt structure",
        ));
    };
    let Some(payload_b64) = parts.next() else {
        return Err(AuthError::CredentialUnavailableOrExpired(
            "malformed jwt structure",
        ));
    };
    let Some(sig_b64) = parts.next() else {
        return Err(AuthError::CredentialUnavailableOrExpired(
            "malformed jwt structure",
        ));
    };
    if parts.next().is_some()
        || header_b64.is_empty()
        || payload_b64.is_empty()
        || sig_b64.is_empty()
    {
        return Err(AuthError::CredentialUnavailableOrExpired(
            "malformed jwt structure",
        ));
    }
    let payload_bytes = URL_SAFE_NO_PAD.decode(payload_b64).map_err(|_| {
        AuthError::CredentialUnavailableOrExpired("malformed jwt base64url payload")
    })?;
    serde_json::from_slice::<JwtClaims>(&payload_bytes)
        .map_err(|_| AuthError::CredentialUnavailableOrExpired("malformed jwt claims payload"))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;

    use jsonwebtoken::{DecodingKey, Validation, decode, decode_header};
    use tempfile::TempDir;

    use crate::ConfigError;

    use super::*;

    const TEST_SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";

    fn base_env() -> BTreeMap<String, String> {
        BTreeMap::from([
            (
                "ORION_WORKER_SERVER_WS_URL".to_owned(),
                "wss://orion.example.com/v1/workers".to_owned(),
            ),
            ("ORION_WORKER_ID".to_owned(), "worker-01".to_owned()),
            ("ORION_WORKER_ENVIRONMENT_ID".to_owned(), "env01".to_owned()),
            ("ORION_WORKER_HOSTNAME".to_owned(), "node-01".to_owned()),
        ])
    }

    fn sign_token(claims: &JwtClaims, secret: &str) -> String {
        encode(
            &Header::new(Algorithm::HS256),
            claims,
            &EncodingKey::from_secret(secret.as_bytes()),
        )
        .expect("encode jwt")
    }

    fn runner_claims(now: i64, exp: i64, sub: &str, env_id: &str) -> JwtClaims {
        JwtClaims {
            iss: SERVER_RUNNER_JWT_POLICY.iss.to_owned(),
            aud: vec![SERVER_RUNNER_JWT_POLICY.aud.to_owned()],
            sub: sub.to_owned(),
            environment_id: env_id.to_owned(),
            scope: "runner.connect".to_owned(),
            nbf: now,
            exp,
            jti: "jti-01".to_owned(),
        }
    }

    #[test]
    fn file_atomic_rename_rotation() {
        let dir = TempDir::new().expect("tempdir");
        let jwt_path = dir.path().join("worker.jwt");
        let tmp_path = dir.path().join("worker.jwt.new");

        let now = 1_700_000_000;
        let tok1 = sign_token(
            &runner_claims(now, now + 120, "worker-01", "env01"),
            TEST_SECRET,
        );
        let tok2 = sign_token(
            &runner_claims(now, now + 600, "worker-01", "env01"),
            TEST_SECRET,
        );
        fs::write(&jwt_path, &tok1).expect("write initial jwt");

        let mut env = base_env();
        env.insert(
            "ORION_WORKER_JWT_FILE".to_owned(),
            jwt_path.display().to_string(),
        );
        let cfg = WorkerConfig::from_env_map(&env).expect("config");
        let provider = CredentialProvider::from_config(&cfg).expect("provider");

        let cred1 = provider.load_credential_at(now).expect("load tok1");
        assert_eq!(cred1.token(), tok1);
        assert_eq!(cred1.nbf, now);
        assert_eq!(cred1.exp, now + 120);

        fs::write(&tmp_path, &tok2).expect("write rotated jwt");
        fs::rename(&tmp_path, &jwt_path).expect("atomic rename");

        let cred2 = provider.load_credential_at(now).expect("load tok2");
        assert_eq!(cred2.token(), tok2);
        assert_eq!(cred2.exp, now + 600);
    }

    #[test]
    fn local_hs256_signing_passes_server_policy() {
        let dir = TempDir::new().expect("tempdir");
        let secret_path = dir.path().join("hmac.secret");
        fs::write(&secret_path, format!("{TEST_SECRET}\n")).expect("write secret");

        let mut env = base_env();
        env.insert("ORION_WORKER_LOCAL_SIGNING".to_owned(), "1".to_owned());
        env.insert(
            "ORION_WORKER_JWT_HMAC_SECRET_FILE".to_owned(),
            secret_path.display().to_string(),
        );
        env.insert("ORION_WORKER_JWT_TTL_SECS".to_owned(), "450".to_owned());
        env.insert("ORION_JWT_CURRENT_KEY_ID".to_owned(), "k2026".to_owned());
        let cfg = WorkerConfig::from_env_map(&env).expect("config");
        let provider = CredentialProvider::from_config(&cfg).expect("provider");

        let now = 1_700_000_000;
        let cred = provider.load_credential_at(now).expect("sign local jwt");
        assert_eq!(cred.nbf, now);
        assert_eq!(cred.exp, now + 450);

        let header = decode_header(cred.token()).expect("decode header");
        assert_eq!(header.alg, Algorithm::HS256);
        assert_eq!(header.kid.as_deref(), Some("k2026"));

        let mut validation = Validation::new(Algorithm::HS256);
        validation.validate_exp = false;
        validation.validate_nbf = false;
        validation.set_audience(&[SERVER_RUNNER_JWT_POLICY.aud]);
        validation.set_issuer(&[SERVER_RUNNER_JWT_POLICY.iss]);
        let decoded = decode::<JwtClaims>(
            cred.token(),
            &DecodingKey::from_secret(TEST_SECRET.as_bytes()),
            &validation,
        )
        .expect("verify HS256 signature");
        assert_eq!(decoded.claims.sub, "worker-01");
        assert_eq!(decoded.claims.environment_id, "env01");
        assert_eq!(decoded.claims.scope, "runner.connect");
        decoded
            .claims
            .validate(now, &SERVER_RUNNER_JWT_POLICY)
            .expect("passes SERVER_RUNNER_JWT_POLICY");
    }

    #[test]
    fn rejects_both_or_neither_credential_modes() {
        let dir = TempDir::new().expect("tempdir");
        let jwt_path = dir.path().join("worker.jwt");
        let secret_path = dir.path().join("hmac.secret");

        // Neither configured -> rejected at WorkerConfig::from_env_map (startup gate)
        assert!(WorkerConfig::from_env_map(&base_env()).is_err());

        // Both configured -> rejected at WorkerConfig::from_env_map
        let mut both = base_env();
        both.insert(
            "ORION_WORKER_JWT_FILE".to_owned(),
            jwt_path.display().to_string(),
        );
        both.insert("ORION_WORKER_LOCAL_SIGNING".to_owned(), "1".to_owned());
        both.insert(
            "ORION_WORKER_JWT_HMAC_SECRET_FILE".to_owned(),
            secret_path.display().to_string(),
        );
        assert!(WorkerConfig::from_env_map(&both).is_err());

        // Local signing without secret file -> rejected at WorkerConfig::from_env_map
        let mut missing_secret = base_env();
        missing_secret.insert("ORION_WORKER_LOCAL_SIGNING".to_owned(), "1".to_owned());
        assert!(WorkerConfig::from_env_map(&missing_secret).is_err());

        // Secret file without local signing -> rejected at WorkerConfig::from_env_map
        let mut missing_flag = base_env();
        missing_flag.insert(
            "ORION_WORKER_JWT_HMAC_SECRET_FILE".to_owned(),
            secret_path.display().to_string(),
        );
        assert!(WorkerConfig::from_env_map(&missing_flag).is_err());

        // Defense in depth: manually constructed invalid WorkerConfig structs are also rejected by CredentialProvider::from_config
        let mut valid_env = base_env();
        valid_env.insert(
            "ORION_WORKER_JWT_FILE".to_owned(),
            jwt_path.display().to_string(),
        );
        let valid_cfg = WorkerConfig::from_env_map(&valid_env).expect("valid config");

        let mut cfg_none = valid_cfg.clone();
        cfg_none.jwt_file = None;
        assert!(matches!(
            CredentialProvider::from_config(&cfg_none),
            Err(AuthError::InvalidConfiguration(_))
        ));

        let mut cfg_both = valid_cfg.clone();
        cfg_both.local_signing = true;
        cfg_both.jwt_hmac_secret_file = Some(secret_path.clone());
        assert!(matches!(
            CredentialProvider::from_config(&cfg_both),
            Err(AuthError::InvalidConfiguration(_))
        ));

        let mut cfg_missing_secret = valid_cfg.clone();
        cfg_missing_secret.jwt_file = None;
        cfg_missing_secret.local_signing = true;
        assert!(matches!(
            CredentialProvider::from_config(&cfg_missing_secret),
            Err(AuthError::InvalidConfiguration(_))
        ));

        let mut cfg_missing_flag = valid_cfg;
        cfg_missing_flag.jwt_file = None;
        cfg_missing_flag.jwt_hmac_secret_file = Some(secret_path);
        assert!(matches!(
            CredentialProvider::from_config(&cfg_missing_flag),
            Err(AuthError::InvalidConfiguration(_))
        ));
    }

    #[test]
    fn rejects_deleted_empty_oversized_and_expired_jwt_files() {
        let dir = TempDir::new().expect("tempdir");
        let jwt_path = dir.path().join("worker.jwt");
        let mut env = base_env();
        env.insert(
            "ORION_WORKER_JWT_FILE".to_owned(),
            jwt_path.display().to_string(),
        );
        let cfg = WorkerConfig::from_env_map(&env).expect("config");
        let provider = CredentialProvider::from_config(&cfg).expect("provider");
        let now = 1_700_000_000;

        // Missing file
        assert!(matches!(
            provider.load_credential_at(now),
            Err(AuthError::CredentialUnavailableOrExpired(_))
        ));

        // Empty file
        fs::write(&jwt_path, "   \n").expect("empty");
        assert!(matches!(
            provider.load_credential_at(now),
            Err(AuthError::CredentialUnavailableOrExpired(_))
        ));

        // Oversized > 16 KiB
        fs::write(&jwt_path, "a".repeat(MAX_JWT_FILE_BYTES + 1)).expect("oversized");
        assert!(matches!(
            provider.load_credential_at(now),
            Err(AuthError::CredentialUnavailableOrExpired(_))
        ));

        // Expired token
        let expired = sign_token(
            &runner_claims(now - 200, now - 10, "worker-01", "env01"),
            TEST_SECRET,
        );
        fs::write(&jwt_path, expired).expect("expired");
        assert!(matches!(
            provider.load_credential_at(now),
            Err(AuthError::CredentialUnavailableOrExpired(_))
        ));

        // Deleted after valid load
        let valid = sign_token(
            &runner_claims(now, now + 120, "worker-01", "env01"),
            TEST_SECRET,
        );
        fs::write(&jwt_path, valid).expect("valid");
        assert!(provider.load_credential_at(now).is_ok());
        fs::remove_file(&jwt_path).expect("delete");
        assert!(matches!(
            provider.load_credential_at(now),
            Err(AuthError::CredentialUnavailableOrExpired(_))
        ));
    }

    #[test]
    fn rejects_mismatched_sub_environment_and_short_secret() {
        let dir = TempDir::new().expect("tempdir");
        let jwt_path = dir.path().join("worker.jwt");
        let now = 1_700_000_000;

        let mut env = base_env();
        env.insert(
            "ORION_WORKER_JWT_FILE".to_owned(),
            jwt_path.display().to_string(),
        );
        let cfg = WorkerConfig::from_env_map(&env).expect("config");
        let provider = CredentialProvider::from_config(&cfg).expect("provider");

        // Wrong sub
        let bad_sub = sign_token(
            &runner_claims(now, now + 120, "other-worker", "env01"),
            TEST_SECRET,
        );
        fs::write(&jwt_path, bad_sub).expect("bad sub");
        assert!(matches!(
            provider.load_credential_at(now),
            Err(AuthError::CredentialUnavailableOrExpired(_))
        ));

        // Wrong environment_id
        let bad_env = sign_token(
            &runner_claims(now, now + 120, "worker-01", "env99"),
            TEST_SECRET,
        );
        fs::write(&jwt_path, bad_env).expect("bad env");
        assert!(matches!(
            provider.load_credential_at(now),
            Err(AuthError::CredentialUnavailableOrExpired(_))
        ));

        // Short HMAC secret (< 32 bytes)
        let secret_path = dir.path().join("short.secret");
        fs::write(&secret_path, "too-short-secret").expect("short secret");
        let mut local_env = base_env();
        local_env.insert("ORION_WORKER_LOCAL_SIGNING".to_owned(), "1".to_owned());
        local_env.insert(
            "ORION_WORKER_JWT_HMAC_SECRET_FILE".to_owned(),
            secret_path.display().to_string(),
        );
        let local_cfg = WorkerConfig::from_env_map(&local_env).expect("local cfg");
        let local_provider = CredentialProvider::from_config(&local_cfg).expect("local provider");
        assert!(matches!(
            local_provider.load_credential_at(now),
            Err(AuthError::CredentialUnavailableOrExpired(_))
        ));
    }

    #[test]
    fn debug_and_error_never_leak_token_or_secret_material() {
        let dir = TempDir::new().expect("tempdir");
        let secret_path = dir.path().join("super-secret-hmac-key.txt");
        let sentinel_secret = "SENTINEL_SECRET_VALUE_MUST_NEVER_LEAK_1234567890";
        fs::write(&secret_path, sentinel_secret).expect("write secret");

        let mut env = base_env();
        env.insert("ORION_WORKER_LOCAL_SIGNING".to_owned(), "1".to_owned());
        env.insert(
            "ORION_WORKER_JWT_HMAC_SECRET_FILE".to_owned(),
            secret_path.display().to_string(),
        );
        let cfg = WorkerConfig::from_env_map(&env).expect("config");
        let provider = CredentialProvider::from_config(&cfg).expect("provider");
        let cred = provider.load_credential_at(1_700_000_000).expect("cred");

        let cred_dbg = format!("{cred:?}");
        let prov_dbg = format!("{provider:?}");
        assert!(!cred_dbg.contains(cred.token()));
        assert!(!cred_dbg.contains(sentinel_secret));
        assert!(cred_dbg.contains("[REDACTED]"));
        assert!(!prov_dbg.contains("super-secret-hmac-key.txt"));
        assert!(!prov_dbg.contains(sentinel_secret));

        // Error messages also never leak file paths or secrets
        fs::write(&secret_path, "short").expect("short");
        let err = provider
            .load_credential_at(1_700_000_000)
            .expect_err("short secret fails");
        let err_disp = format!("{err}");
        let err_dbg = format!("{err:?}");
        assert!(!err_disp.contains("super-secret-hmac-key.txt"));
        assert!(!err_dbg.contains("super-secret-hmac-key.txt"));
        assert!(!err_disp.contains("short\n"));
    }

    #[test]
    fn rejects_unrecognized_orion_jwt_keys_and_registers_auth_keys() {
        for key in [
            "ORION_WORKER_JWT_FILE",
            "ORION_WORKER_LOCAL_SIGNING",
            "ORION_WORKER_JWT_HMAC_SECRET_FILE",
            "ORION_WORKER_JWT_TTL_SECS",
            "ORION_JWT_ISSUER",
            "ORION_JWT_AUDIENCE",
            "ORION_JWT_CURRENT_KEY_ID",
        ] {
            assert!(
                WorkerConfig::SUPPORTED_ENV_KEYS.contains(&key),
                "missing auth key in SUPPORTED_ENV_KEYS: {key}"
            );
        }

        let mut env = base_env();
        env.insert("ORION_JWT_UNKNOWN_FLAG".to_owned(), "1".to_owned());
        assert_eq!(
            WorkerConfig::from_env_map(&env),
            Err(ConfigError::UnrecognizedEnvKey(
                "ORION_JWT_UNKNOWN_FLAG".to_owned()
            ))
        );
    }
}
