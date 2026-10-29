use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;

use super::generator::Generator;

/// Failures while talking to the PT01-03 test topology.
#[derive(Debug, thiserror::Error)]
pub enum InfraError {
    #[error("{0}")]
    Message(String),
}

impl InfraError {
    pub fn from_message(text: impl Into<String>) -> Self {
        Self::Message(text.into())
    }
}

#[derive(Debug, Deserialize)]
struct Manifest {
    run_id: String,
    compose_project: String,
    postgres: PostgresEndpoint,
    rustfs: RustfsEndpoint,
}

#[derive(Debug, Deserialize)]
struct PostgresEndpoint {
    host: String,
    port: String,
    database: String,
    user: String,
}

#[derive(Debug, Deserialize)]
struct RustfsEndpoint {
    endpoint: String,
    bucket: String,
    prefix: String,
}

/// Loopback test-infra session. Credentials stay in Compose `--env-file`.
pub struct InfraSession {
    root: PathBuf,
    manifest: Manifest,
    jwt_hmac_secret: String,
}

impl std::fmt::Debug for InfraSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InfraSession")
            .field("run_id", &self.manifest.run_id)
            .field("compose_project", &self.manifest.compose_project)
            .field("postgres_host", &self.manifest.postgres.host)
            .field("postgres_port", &self.manifest.postgres.port)
            .field("postgres_database", &self.manifest.postgres.database)
            .field("rustfs_endpoint", &self.manifest.rustfs.endpoint)
            .field("rustfs_bucket", &self.manifest.rustfs.bucket)
            .field("rustfs_prefix", &self.manifest.rustfs.prefix)
            .finish()
    }
}

/// A scratch object stored under this run's prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScratchObject {
    pub key: String,
    pub body: String,
}

impl InfraSession {
    /// Load `RUN_ID`, `.env.test` key presence, and the derived endpoints manifest.
    /// There is no fallback to shared databases or guessed ports.
    pub fn from_env() -> Result<Self, InfraError> {
        let run_id =
            std::env::var("RUN_ID").map_err(|_| InfraError::from_message("RUN_ID is required"))?;
        if run_id.is_empty() {
            return Err(InfraError::from_message(
                "RUN_ID is required and must be non-empty",
            ));
        }
        let root = repo_root()?;
        require_env_test_keys(&root.join(".env.test"))?;
        let manifest_path = root
            .join(".tmp/test-infra")
            .join(&run_id)
            .join("endpoints.json");
        let raw = fs::read_to_string(&manifest_path).map_err(|_| {
            InfraError::from_message(format!(
                "missing manifest {}; run scripts/test-infra/setup.sh first",
                manifest_path.display()
            ))
        })?;
        let manifest: Manifest = serde_json::from_str(&raw)
            .map_err(|_| InfraError::from_message("endpoints.json is not valid JSON"))?;
        if manifest.run_id != run_id {
            return Err(InfraError::from_message(
                "manifest run_id does not match RUN_ID",
            ));
        }
        if manifest.postgres.host != "127.0.0.1" {
            return Err(InfraError::from_message(
                "manifest postgres host must be 127.0.0.1",
            ));
        }
        if manifest.rustfs.prefix != format!("run/{run_id}") {
            return Err(InfraError::from_message(
                "manifest rustfs prefix must be run/<RUN_ID>",
            ));
        }
        validate_loopback_http_endpoint(&manifest.rustfs.endpoint)?;
        let lowered = raw.to_ascii_lowercase();
        if lowered.contains("password") || lowered.contains("secret") {
            return Err(InfraError::from_message(
                "manifest must not contain credentials",
            ));
        }
        let env_text = fs::read_to_string(root.join(".env.test"))
            .map_err(|_| InfraError::from_message("cannot read .env.test"))?;
        let jwt_hmac_secret =
            env_file_value(&env_text, "ORION_TEST_JWT_HMAC_SECRET").ok_or_else(|| {
                InfraError::from_message(
                    "missing required key ORION_TEST_JWT_HMAC_SECRET in .env.test",
                )
            })?;
        if jwt_hmac_secret.len() < 32 {
            return Err(InfraError::from_message(
                "jwt hmac secret must be at least 32 bytes",
            ));
        }
        Ok(Self {
            root,
            manifest,
            jwt_hmac_secret,
        })
    }

    /// Session value used to prove `Debug` omits the HMAC secret.
    #[doc(hidden)]
    pub fn holding_hmac_secret(secret: impl Into<String>) -> Self {
        Self {
            root: PathBuf::from("."),
            manifest: Manifest {
                run_id: "probe".to_owned(),
                compose_project: "probe".to_owned(),
                postgres: PostgresEndpoint {
                    host: "127.0.0.1".to_owned(),
                    port: "1".to_owned(),
                    database: "db".to_owned(),
                    user: "user".to_owned(),
                },
                rustfs: RustfsEndpoint {
                    endpoint: "http://127.0.0.1:1".to_owned(),
                    bucket: "bucket".to_owned(),
                    prefix: "run/probe".to_owned(),
                },
            },
            jwt_hmac_secret: secret.into(),
        }
    }

    pub fn jwt_hmac_secret(&self) -> &str {
        &self.jwt_hmac_secret
    }

    pub fn postgres_host(&self) -> &str {
        &self.manifest.postgres.host
    }

    pub fn postgres_port(&self) -> &str {
        &self.manifest.postgres.port
    }

    pub fn postgres_database(&self) -> &str {
        &self.manifest.postgres.database
    }

    pub fn postgres_user(&self) -> &str {
        &self.manifest.postgres.user
    }

    pub fn postgres_password(&self) -> Result<String, InfraError> {
        let text = fs::read_to_string(self.root.join(".env.test"))
            .map_err(|_| InfraError::from_message("cannot read .env.test"))?;
        env_file_value(&text, "ORION_TEST_PG_PASSWORD").ok_or_else(|| {
            InfraError::from_message("missing required key ORION_TEST_PG_PASSWORD in .env.test")
        })
    }

    pub fn postgres_connect_url(&self) -> Result<PostgresConnectUrl, InfraError> {
        connect_url_from_parts(
            self.postgres_host(),
            self.postgres_port(),
            self.postgres_database(),
            self.postgres_user(),
            &self.postgres_password()?,
        )
    }

    pub fn rustfs_endpoint(&self) -> Result<String, InfraError> {
        validate_loopback_http_endpoint(&self.manifest.rustfs.endpoint)?;
        Ok(self.manifest.rustfs.endpoint.clone())
    }

    pub fn s3_bucket(&self) -> &str {
        &self.manifest.rustfs.bucket
    }

    pub fn s3_access_key_id(&self) -> Result<String, InfraError> {
        let text = fs::read_to_string(self.root.join(".env.test"))
            .map_err(|_| InfraError::from_message("cannot read .env.test"))?;
        env_file_value(&text, "ORION_TEST_S3_ACCESS_KEY_ID").ok_or_else(|| {
            InfraError::from_message(
                "missing required key ORION_TEST_S3_ACCESS_KEY_ID in .env.test",
            )
        })
    }

    pub fn s3_secret_access_key(&self) -> Result<String, InfraError> {
        let text = fs::read_to_string(self.root.join(".env.test"))
            .map_err(|_| InfraError::from_message("cannot read .env.test"))?;
        env_file_value(&text, "ORION_TEST_S3_SECRET_ACCESS_KEY").ok_or_else(|| {
            InfraError::from_message(
                "missing required key ORION_TEST_S3_SECRET_ACCESS_KEY in .env.test",
            )
        })
    }

    pub fn s3_connect(&self) -> Result<S3Connect, InfraError> {
        s3_connect(
            &self.rustfs_endpoint()?,
            self.s3_bucket(),
            &self.s3_access_key_id()?,
            &self.s3_secret_access_key()?,
        )
    }

    pub fn run_id(&self) -> &str {
        &self.manifest.run_id
    }

    pub fn prefix(&self) -> &str {
        &self.manifest.rustfs.prefix
    }

    pub fn assert_fresh_public_schema(&self) -> Result<(), InfraError> {
        let count = self
            .psql("SELECT count(*) FROM pg_tables WHERE schemaname = 'public'")?
            .trim()
            .to_owned();
        if count != "0" {
            return Err(InfraError::from_message(format!(
                "expected empty public schema, found {count} tables"
            )));
        }
        Ok(())
    }

    pub fn with_scratch_table<T>(
        &self,
        body: impl FnOnce(&Self) -> Result<T, InfraError>,
    ) -> Result<T, InfraError> {
        self.psql("CREATE TABLE orion_test_scratch (id text PRIMARY KEY, payload text NOT NULL)")?;
        let result = body(self);
        let drop = self.psql("DROP TABLE IF EXISTS orion_test_scratch");
        match (result, drop) {
            (Ok(value), Ok(_)) => Ok(value),
            (Err(err), _) => {
                let _ = self.psql("DROP TABLE IF EXISTS orion_test_scratch");
                Err(err)
            }
            (Ok(_), Err(err)) => Err(err),
        }
    }

    pub fn insert_scratch_row(&self, payload: &str) -> Result<(), InfraError> {
        let id = sql_literal(self.run_id());
        let payload = sql_literal(payload);
        self.psql(&format!(
            "INSERT INTO orion_test_scratch (id, payload) VALUES ({id}, {payload})"
        ))?;
        Ok(())
    }

    pub fn scratch_row_count(&self) -> Result<i64, InfraError> {
        self.psql("SELECT count(*) FROM orion_test_scratch")?
            .trim()
            .parse()
            .map_err(|_| InfraError::from_message("scratch row count is not a number"))
    }

    fn compose_exec(&self, service: &str, script: &str) -> Result<String, InfraError> {
        let env_file = self.root.join(".env.test");
        let compose_file = self.root.join("docker-compose.test.yml");
        let env_file = env_file
            .to_str()
            .ok_or_else(|| InfraError::from_message("repository path is not valid UTF-8"))?;
        let compose_file = compose_file
            .to_str()
            .ok_or_else(|| InfraError::from_message("repository path is not valid UTF-8"))?;
        let output = Command::new("docker")
            .current_dir(&self.root)
            .args([
                "compose",
                "-p",
                &self.manifest.compose_project,
                "--env-file",
                env_file,
                "-f",
                compose_file,
                "--profile",
                "integration",
                "exec",
                "-T",
                service,
                "/bin/sh",
                "-c",
                script,
            ])
            .output()
            .map_err(|err| {
                InfraError::from_message(format!("docker compose exec failed: {err}"))
            })?;
        if !output.status.success() {
            return Err(InfraError::from_message(format!(
                "{service} command failed with status {}",
                output.status
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    fn psql(&self, sql: &str) -> Result<String, InfraError> {
        let user = &self.manifest.postgres.user;
        let database = &self.manifest.postgres.database;
        self.compose_exec(
            "postgres",
            &format!("psql -U {user} -d {database} -Atc {}", sh_single_quote(sql)),
        )
    }

    fn rc(&self, script: &str) -> Result<String, InfraError> {
        self.compose_exec("rustfs-init", script)
    }

    pub fn put_scratch(
        &self,
        generator: Generator,
        name: &str,
        body: &str,
    ) -> Result<ScratchObject, InfraError> {
        let key = generator.scratch_object_key(&self.manifest.run_id, name);
        let bucket = &self.manifest.rustfs.bucket;
        let escaped = body.replace('\'', "");
        self.rc(&format!(
            "printf '%s\\n' '{escaped}' | /usr/bin/rc pipe rustfs/{bucket}/{key} >/dev/null"
        ))?;
        Ok(ScratchObject {
            key,
            body: format!("{escaped}\n"),
        })
    }

    pub fn get_scratch(&self, key: &str) -> Result<String, InfraError> {
        let bucket = &self.manifest.rustfs.bucket;
        self.rc(&format!("/usr/bin/rc cat rustfs/{bucket}/{key}"))
    }

    pub fn delete_scratch(&self, key: &str) -> Result<(), InfraError> {
        let bucket = &self.manifest.rustfs.bucket;
        self.rc(&format!("/usr/bin/rc rm rustfs/{bucket}/{key} >/dev/null"))?;
        Ok(())
    }

    pub fn list_prefix(&self, prefix: &str) -> Result<String, InfraError> {
        let bucket = &self.manifest.rustfs.bucket;
        self.rc(&format!("/usr/bin/rc ls rustfs/{bucket}/{prefix}/ || true"))
    }

    pub fn assert_foreign_prefix_empty(&self) -> Result<(), InfraError> {
        let listed = self.list_prefix("run/foreign-not-this-run")?;
        if !listed.trim().is_empty() {
            return Err(InfraError::from_message(
                "foreign RUN_ID prefix is not isolated from this bucket listing",
            ));
        }
        Ok(())
    }
}

/// Loopback PostgreSQL URL. `Debug`/`Display` never include the password.
#[derive(Clone, PartialEq, Eq)]
pub struct PostgresConnectUrl {
    user: String,
    password: String,
    host: String,
    port: u16,
    database: String,
}

impl PostgresConnectUrl {
    /// Full URL for sqlx. Callers must not log this value.
    pub fn as_url(&self) -> String {
        format!(
            "postgres://{}:{}@{}:{}/{}",
            encode_userinfo(&self.user),
            encode_userinfo(&self.password),
            self.host,
            self.port,
            encode_path_segment(&self.database)
        )
    }

    fn redacted(&self) -> String {
        format!(
            "postgres://{}:***@{}:{}/{}",
            encode_userinfo(&self.user),
            self.host,
            self.port,
            encode_path_segment(&self.database)
        )
    }
}

impl std::fmt::Debug for PostgresConnectUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.redacted())
    }
}

impl std::fmt::Display for PostgresConnectUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.redacted())
    }
}

/// Loopback S3-compatible endpoint. `Debug`/`Display` never include the secret.
#[derive(Clone, PartialEq, Eq)]
pub struct S3Connect {
    endpoint: String,
    bucket: String,
    access_key_id: String,
    secret: String,
}

impl S3Connect {
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    pub fn access_key_id(&self) -> &str {
        &self.access_key_id
    }

    /// Caller must not log this value.
    pub fn secret(&self) -> &str {
        &self.secret
    }

    fn redacted(&self) -> String {
        format!(
            "s3://{}:***@{} /{}",
            self.access_key_id, self.endpoint, self.bucket
        )
    }
}

impl std::fmt::Debug for S3Connect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.redacted())
    }
}

impl std::fmt::Display for S3Connect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.redacted())
    }
}

/// Build an S3 connect record. Endpoint host must be `127.0.0.1`.
pub fn s3_connect(
    endpoint: &str,
    bucket: &str,
    access_key_id: &str,
    secret: &str,
) -> Result<S3Connect, InfraError> {
    validate_loopback_http_endpoint(endpoint)?;
    if bucket.is_empty() || access_key_id.is_empty() || secret.is_empty() {
        return Err(InfraError::from_message(
            "s3 bucket, access_key_id, and secret must be non-empty",
        ));
    }
    Ok(S3Connect {
        endpoint: endpoint.to_owned(),
        bucket: bucket.to_owned(),
        access_key_id: access_key_id.to_owned(),
        secret: secret.to_owned(),
    })
}

fn validate_loopback_http_endpoint(endpoint: &str) -> Result<(), InfraError> {
    const PREFIX: &str = "http://127.0.0.1:";
    let Some(rest) = endpoint.strip_prefix(PREFIX) else {
        return Err(InfraError::from_message(
            "s3 endpoint must be http://127.0.0.1:<port>",
        ));
    };
    if rest.is_empty() || rest.contains('/') || rest.contains('?') || rest.contains('#') {
        return Err(InfraError::from_message(
            "s3 endpoint must be http://127.0.0.1:<port>",
        ));
    }
    let port: u16 = rest
        .parse()
        .map_err(|_| InfraError::from_message("s3 endpoint port must be a u16"))?;
    if port == 0 {
        return Err(InfraError::from_message("s3 endpoint port must be a u16"));
    }
    Ok(())
}

/// Build a connect URL. Host must be `127.0.0.1`.
pub fn postgres_connect_url(
    host: &str,
    port: &str,
    database: &str,
    user: &str,
    password: &str,
) -> Result<PostgresConnectUrl, InfraError> {
    connect_url_from_parts(host, port, database, user, password)
}

fn connect_url_from_parts(
    host: &str,
    port: &str,
    database: &str,
    user: &str,
    password: &str,
) -> Result<PostgresConnectUrl, InfraError> {
    if host != "127.0.0.1" {
        return Err(InfraError::from_message(
            "postgres connect URL host must be 127.0.0.1",
        ));
    }
    if user.is_empty() || database.is_empty() || password.is_empty() {
        return Err(InfraError::from_message(
            "postgres user, database, and password must be non-empty",
        ));
    }
    let port: u16 = port
        .parse()
        .map_err(|_| InfraError::from_message("postgres port must be a u16"))?;
    Ok(PostgresConnectUrl {
        user: user.to_owned(),
        password: password.to_owned(),
        host: host.to_owned(),
        port,
        database: database.to_owned(),
    })
}

fn encode_userinfo(value: &str) -> String {
    encode_percent(value)
}

fn encode_path_segment(value: &str) -> String {
    encode_percent(value)
}

fn encode_percent(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(char::from(byte));
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn repo_root() -> Result<PathBuf, InfraError> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .map_err(|err| InfraError::from_message(format!("cannot resolve repository root: {err}")))
}

fn require_env_test_keys(path: &Path) -> Result<(), InfraError> {
    if !path.is_file() {
        return Err(InfraError::from_message(format!(
            "missing {}; copy .env.test.example",
            path.display()
        )));
    }
    let text =
        fs::read_to_string(path).map_err(|_| InfraError::from_message("cannot read .env.test"))?;
    for key in [
        "ORION_TEST_PG_PASSWORD",
        "ORION_TEST_S3_ACCESS_KEY_ID",
        "ORION_TEST_S3_SECRET_ACCESS_KEY",
        "ORION_TEST_JWT_HMAC_SECRET",
    ] {
        if env_file_value(&text, key).is_none() {
            return Err(InfraError::from_message(format!(
                "missing required key {key} in .env.test"
            )));
        }
    }
    Ok(())
}

fn env_file_value(text: &str, key: &str) -> Option<String> {
    for line in text.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        if name.trim() == key {
            return Some(value.trim().to_owned());
        }
    }
    None
}

fn sql_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn sh_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}
