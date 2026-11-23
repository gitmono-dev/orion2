//! Path-style loopback S3 adapter. Production PT-04 may wrap this in [`RetryingStore`].

use std::time::Duration;

use async_trait::async_trait;
use aws_credential_types::Credentials;
use aws_sdk_s3::Client;
use aws_sdk_s3::config::{
    BehaviorVersion, Region, RequestChecksumCalculation, ResponseChecksumValidation,
    timeout::TimeoutConfig,
};
use aws_sdk_s3::error::SdkError;
use aws_sdk_s3::primitives::ByteStream;
use orion_contracts::error::{ErrorEnvelope, Result};

use crate::constants::PUT_TIMEOUT_MS;
use crate::retry::STORE_TIMEOUT_MESSAGE;
use crate::store::{ObjectStore, PutOutcome};

/// Explicit opt-in environment variable allowing RFC 1123 container-bridge S3
/// endpoints (`http://<rfc1123-host>:<nonzero-port>`) in isolated test networks.
pub const CONTAINER_BRIDGE_ENV: &str = "ORION_ALLOW_CONTAINER_BRIDGE";

fn allow_container_bridge_from_env() -> bool {
    std::env::var(CONTAINER_BRIDGE_ENV).ok().as_deref() == Some("1")
}

/// Loopback (or opt-in container bridge) S3-compatible connect parameters.
/// Secret is not retained on the store.
pub struct AwsS3Config {
    pub endpoint: String,
    pub bucket: String,
    pub access_key_id: String,
    pub secret: String,
}

/// aws-sdk-s3 client with path-style addressing and operation timeout.
pub struct AwsS3Store {
    client: Client,
    bucket: String,
}

impl AwsS3Store {
    pub fn new(config: AwsS3Config) -> Result<Self> {
        Self::new_with_bridge_opt_in(config, allow_container_bridge_from_env())
    }

    pub fn new_with_bridge_opt_in(
        config: AwsS3Config,
        allow_container_bridge: bool,
    ) -> Result<Self> {
        validate_endpoint(&config.endpoint, allow_container_bridge)?;
        if config.bucket.is_empty() || config.access_key_id.is_empty() || config.secret.is_empty() {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "s3 bucket and credentials must be non-empty",
            ));
        }
        let credentials = Credentials::from_keys(config.access_key_id, config.secret, None);
        let timeout = TimeoutConfig::builder()
            .operation_timeout(Duration::from_millis(PUT_TIMEOUT_MS))
            .build();
        let sdk = aws_sdk_s3::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new("us-east-1"))
            .endpoint_url(config.endpoint)
            .force_path_style(true)
            .credentials_provider(credentials)
            .timeout_config(timeout)
            .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
            .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
            .build();
        Ok(Self {
            client: Client::from_conf(sdk),
            bucket: config.bucket,
        })
    }
}

fn is_whatwg_ipv4_number_label(label: &str) -> bool {
    if label.is_empty() {
        return false;
    }
    if label.bytes().all(|byte| byte.is_ascii_digit()) {
        return true;
    }
    if let Some(hex_part) = label
        .strip_prefix("0x")
        .or_else(|| label.strip_prefix("0X"))
    {
        return hex_part.bytes().all(|byte| byte.is_ascii_hexdigit());
    }
    false
}

fn is_valid_rfc1123_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    let mut last_label: &str = "";
    for label in host.split('.') {
        let bytes = label.as_bytes();
        if bytes.is_empty() || bytes.len() > 63 {
            return false;
        }
        if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
            return false;
        }
        if !bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
        {
            return false;
        }
        last_label = label;
    }
    // Reject decimal, octal, and hexadecimal numeric IPv4 forms (WHATWG URL §3.5
    // "ends in a number" / RFC 3696 §2 / POSIX inet_aton forms such as
    // 169.254.169.254, 0251.0376.0251.0376, 0xa9fea9fe, 169.254.0xa9fe, 2852039166).
    !is_whatwg_ipv4_number_label(last_label)
}

fn validate_loopback_endpoint(endpoint: &str) -> Result<()> {
    const PREFIX: &str = "http://127.0.0.1:";
    let Some(rest) = endpoint.strip_prefix(PREFIX) else {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "s3 endpoint must be http://127.0.0.1:<port>",
        ));
    };
    if rest.is_empty() || rest.contains('/') || rest.contains('?') || rest.contains('#') {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "s3 endpoint must be http://127.0.0.1:<port>",
        ));
    }
    if rest.parse::<u16>().is_err() {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "s3 endpoint port must be a u16",
        ));
    }
    Ok(())
}

fn validate_endpoint(endpoint: &str, allow_container_bridge: bool) -> Result<()> {
    if !allow_container_bridge {
        return validate_loopback_endpoint(endpoint);
    }

    let invalid_format = || {
        ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "s3 endpoint must be http://127.0.0.1:<port> or http://<rfc1123-host>:<port>",
        )
    };

    let Some(authority) = endpoint.strip_prefix("http://") else {
        return Err(invalid_format());
    };
    if authority.is_empty()
        || authority.bytes().any(|byte| {
            matches!(byte, b'@' | b'/' | b'?' | b'#' | b'\\')
                || byte.is_ascii_whitespace()
                || byte.is_ascii_control()
        })
    {
        return Err(invalid_format());
    }
    let Some((host, port_str)) = authority.split_once(':') else {
        return Err(invalid_format());
    };
    if port_str.contains(':') {
        return Err(invalid_format());
    }
    let host_ok = host == "127.0.0.1" || is_valid_rfc1123_hostname(host);
    if !host_ok {
        return Err(invalid_format());
    }
    if port_str.is_empty()
        || port_str.starts_with('0')
        || !port_str.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "s3 endpoint port must be a non-zero u16",
        ));
    }
    let port = port_str.parse::<u16>().map_err(|_| {
        ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "s3 endpoint port must be a non-zero u16",
        )
    })?;
    if port == 0 {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "s3 endpoint port must be a non-zero u16",
        ));
    }
    Ok(())
}

fn timeout_envelope() -> ErrorEnvelope {
    ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, STORE_TIMEOUT_MESSAGE)
}

fn http_envelope(status: u16) -> ErrorEnvelope {
    let message = format!("http {status}");
    if (500..600).contains(&status) {
        ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, message)
    } else {
        ErrorEnvelope::new(ErrorEnvelope::INVALID_REQUEST, message)
    }
}

fn map_sdk<E>(err: SdkError<E, aws_sdk_s3::config::http::HttpResponse>) -> ErrorEnvelope {
    if matches!(&err, SdkError::TimeoutError(_)) {
        return timeout_envelope();
    }
    if let Some(raw) = err.raw_response() {
        return http_envelope(raw.status().as_u16());
    }
    ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, "object store request failed")
}

#[async_trait]
impl ObjectStore for AwsS3Store {
    async fn put_if_absent(&self, key: &str, body: &[u8]) -> Result<PutOutcome> {
        let result = self
            .client
            .put_object()
            .bucket(&self.bucket)
            .key(key)
            .body(ByteStream::from(body.to_vec()))
            .if_none_match("*")
            .send()
            .await;
        match result {
            Ok(_) => Ok(PutOutcome::Created),
            Err(err) => {
                if let Some(raw) = err.raw_response() {
                    let status = raw.status().as_u16();
                    if status == 412 || status == 409 {
                        return Ok(PutOutcome::Exists);
                    }
                    return Err(http_envelope(status));
                }
                Err(map_sdk(err))
            }
        }
    }

    async fn get(&self, key: &str) -> Result<Vec<u8>> {
        let result = self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(key)
            .send()
            .await;
        match result {
            Ok(out) => {
                let bytes = out
                    .body
                    .collect()
                    .await
                    .map_err(|_| timeout_envelope())?
                    .into_bytes();
                Ok(bytes.to_vec())
            }
            Err(err) => {
                if let Some(raw) = err.raw_response() {
                    let status = raw.status().as_u16();
                    if status == 404 {
                        return Err(ErrorEnvelope::new(
                            ErrorEnvelope::NOT_FOUND,
                            "object was not found",
                        ));
                    }
                    return Err(http_envelope(status));
                }
                Err(map_sdk(err))
            }
        }
    }

    async fn head_object(&self, key: &str) -> Result<()> {
        let result = self
            .client
            .head_object()
            .bucket(&self.bucket)
            .key(key)
            .send()
            .await;
        match result {
            Ok(_) => Ok(()),
            Err(err) => {
                if let Some(raw) = err.raw_response() {
                    let status = raw.status().as_u16();
                    if status == 404 {
                        return Err(ErrorEnvelope::new(
                            ErrorEnvelope::NOT_FOUND,
                            "object was not found",
                        ));
                    }
                    return Err(http_envelope(status));
                }
                Err(map_sdk(err))
            }
        }
    }

    async fn delete(&self, key: &str) -> Result<()> {
        let result = self
            .client
            .delete_object()
            .bucket(&self.bucket)
            .key(key)
            .send()
            .await;
        match result {
            Ok(_) => Ok(()),
            Err(err) => {
                if let Some(raw) = err.raw_response() {
                    let status = raw.status().as_u16();
                    if status == 404 {
                        return Ok(());
                    }
                    return Err(http_envelope(status));
                }
                Err(map_sdk(err))
            }
        }
    }
}

const PREFLIGHT_BODY: &[u8] = b"orion2 preflight\n";

pub fn preflight_object_key(boot_id: &str) -> Result<String> {
    if boot_id.is_empty()
        || boot_id.len() > 128
        || !boot_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "invalid preflight boot id",
        ));
    }
    Ok(format!(".preflight/{boot_id}"))
}

pub async fn cleanup_preflight_object<S: ObjectStore>(store: &S, key: &str) {
    if matches!(store.get(key).await, Ok(body) if body.as_slice() == PREFLIGHT_BODY) {
        let _ = store.delete(key).await;
    }
}

pub async fn preflight_roundtrip<S: ObjectStore>(store: &S, boot_id: &str) -> Result<()> {
    let key = preflight_object_key(boot_id)?;
    match store.put_if_absent(&key, PREFLIGHT_BODY).await {
        Ok(PutOutcome::Created) => {
            let result = match store.get(&key).await {
                Ok(body) if body.as_slice() == PREFLIGHT_BODY => Ok(()),
                Ok(_) => Err(ErrorEnvelope::new(
                    ErrorEnvelope::UNAVAILABLE,
                    "object store preflight content mismatch",
                )),
                Err(err) => Err(err),
            };
            let cleanup = store.delete(&key).await;
            match (result, cleanup) {
                (Ok(()), Ok(())) => Ok(()),
                (Err(err), _) => Err(err),
                (Ok(()), Err(err)) => Err(err),
            }
        }
        Ok(PutOutcome::Exists) => Err(ErrorEnvelope::new(
            ErrorEnvelope::CONFLICT,
            "object store preflight object already exists",
        )),
        Err(err) => {
            cleanup_preflight_object(store, &key).await;
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AwsS3Config, AwsS3Store, validate_endpoint};

    fn test_config(endpoint: &str) -> AwsS3Config {
        AwsS3Config {
            endpoint: endpoint.to_owned(),
            bucket: "orion2-test".to_owned(),
            access_key_id: "access-key".to_owned(),
            secret: "secret-key".to_owned(),
        }
    }

    #[test]
    fn default_mode_preserves_legacy_loopback_validation_and_rejects_non_loopback() {
        for legacy_accepted in [
            "http://127.0.0.1:9000",
            "http://127.0.0.1:0",
            "http://127.0.0.1:09000",
            "http://127.0.0.1:+9000",
        ] {
            assert!(
                AwsS3Store::new_with_bridge_opt_in(test_config(legacy_accepted), false).is_ok(),
                "default mode must preserve prior loopback parsing for {legacy_accepted}"
            );
        }
        for rejected in [
            "http://rustfs:9000",
            "http://localhost:9000",
            "http://0.0.0.0:9000",
            "http://0xa9fea9fe:80",
            "https://127.0.0.1:9000",
            "http://127.0.0.1:9000/",
            "http://127.0.0.1:9000/bucket",
            "http://127.0.0.1:9000?a=1",
            "http://127.0.0.1:9000#frag",
            "http://user:pass@127.0.0.1:9000",
        ] {
            assert!(
                AwsS3Store::new_with_bridge_opt_in(test_config(rejected), false).is_err(),
                "default mode must reject {rejected}"
            );
        }
    }

    #[test]
    fn bridge_opt_in_accepts_loopback_and_valid_rfc1123_hostnames() {
        for accepted in [
            "http://127.0.0.1:9000",
            "http://rustfs:9000",
            "http://rustfs-1:9000",
            "http://s3.orion2.internal:9000",
            "http://a1-b2.c3-d4.local:1",
            "http://RustFS-01:65535",
            "http://0xhost:9000",
        ] {
            assert!(
                AwsS3Store::new_with_bridge_opt_in(test_config(accepted), true).is_ok(),
                "bridge opt-in must accept {accepted}"
            );
        }
    }

    #[test]
    fn bridge_opt_in_rejects_userinfo_paths_query_fragment_zero_port_and_illegal_hosts() {
        let too_long_label = format!("http://{}:9000", "a".repeat(64));
        let too_long_host = format!(
            "http://{}.{}.{}.{}.{}:9000",
            "a".repeat(60),
            "b".repeat(60),
            "c".repeat(60),
            "d".repeat(60),
            "e".repeat(20)
        );
        for rejected in [
            "https://rustfs:9000",
            "http://rustfs",
            "http://rustfs:",
            "http://rustfs:0",
            "http://rustfs:00",
            "http://rustfs:09000",
            "http://rustfs:+9000",
            "http://rustfs:65536",
            "http://127.0.0.1:0",
            "http://127.0.0.1:+9000",
            "http://127.0.0.1:09000",
            "http://user@rustfs:9000",
            "http://user:pass@rustfs:9000",
            "http://rustfs:9000/",
            "http://rustfs:9000/path",
            "http://rustfs:9000?query=1",
            "http://rustfs:9000#frag",
            "http://rustfs:9000\\evil",
            "http://-rustfs:9000",
            "http://rustfs-:9000",
            "http://rust_fs:9000",
            "http://rust..fs:9000",
            "http://.rustfs:9000",
            "http://rustfs.:9000",
            "http://rust fs:9000",
            "http://rustfs:9000\n",
            "http://[::1]:9000",
            "http://169.254.169.254:80",
            "http://0xa9fea9fe:80",
            "http://0XA9FEA9FE:80",
            "http://0xa9.0xfe.0xa9.0xfe:80",
            "http://169.254.0xa9fe:80",
            "http://0251.0376.0251.0376:80",
            "http://2852039166:80",
            "http://0x7f000001:9000",
            "http://0x:80",
            "http://10.0.0.5:9000",
            "http://0.0.0.0:9000",
            too_long_label.as_str(),
            too_long_host.as_str(),
        ] {
            assert!(
                validate_endpoint(rejected, true).is_err(),
                "bridge opt-in must reject malformed endpoint {rejected}"
            );
        }
    }

    #[test]
    fn default_new_rejects_bridge_hostname_when_env_unset() {
        // Under default test execution ORION_ALLOW_CONTAINER_BRIDGE is unset, so
        // AwsS3Store::new enforces strict 127.0.0.1 loopback validation.
        if std::env::var(super::CONTAINER_BRIDGE_ENV).ok().as_deref() != Some("1") {
            assert!(AwsS3Store::new(test_config("http://rustfs:9000")).is_err());
            assert!(AwsS3Store::new(test_config("http://127.0.0.1:9000")).is_ok());
        }
    }
}
