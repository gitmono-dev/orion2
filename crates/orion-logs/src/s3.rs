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

/// Loopback S3-compatible connect parameters. Secret is not retained on the store.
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
        validate_loopback_endpoint(&config.endpoint)?;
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
