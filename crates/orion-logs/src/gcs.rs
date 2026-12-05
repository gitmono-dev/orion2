//! Native Google Cloud Storage adapter backed by `object_store` (GCP feature).
//!
//! Uses `GoogleCloudStorageBuilder::new()` so environment overrides are never
//! read by the client builder. Production deployments authenticate via GKE
//! Workload Identity or well-known local ADC, never HMAC keys or explicit
//! service-account key files.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use object_store::gcp::GoogleCloudStorageBuilder;
use object_store::path::Path as ObjectPath;
use object_store::{
    ClientOptions, ObjectStore as _, ObjectStoreExt as _, PutMode, PutOptions, PutPayload,
    RetryConfig,
};
use orion_contracts::error::{ErrorEnvelope, Result};

use crate::constants::PUT_TIMEOUT_MS;
use crate::store::{ObjectStore, PutOutcome};

/// Connect timeout for GCS HTTP requests (strictly below [`PUT_TIMEOUT_MS`]).
pub const GCS_CONNECT_TIMEOUT_MS: u64 = 2_000;
/// Request/read timeout for GCS HTTP requests (strictly below [`PUT_TIMEOUT_MS`]).
pub const GCS_REQUEST_TIMEOUT_MS: u64 = 4_000;

const _: () = assert!(GCS_CONNECT_TIMEOUT_MS < PUT_TIMEOUT_MS);
const _: () = assert!(GCS_REQUEST_TIMEOUT_MS < PUT_TIMEOUT_MS);

/// Connection parameters for [`GcsStore`]. Holds only the bucket name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcsConfig {
    pub bucket: String,
}

/// Internal seam allowing unit tests to exercise [`GcsStore`] without real GCS.
#[async_trait]
trait GcsBackend: Send + Sync {
    async fn put_if_absent(&self, path: &ObjectPath, body: &[u8]) -> Result<PutOutcome>;
    async fn get(&self, path: &ObjectPath) -> Result<Vec<u8>>;
    async fn head_object(&self, path: &ObjectPath) -> Result<()>;
    async fn delete(&self, path: &ObjectPath) -> Result<()>;
}

fn production_client_options() -> ClientOptions {
    ClientOptions::new()
        .with_allow_http(false)
        .with_connect_timeout(Duration::from_millis(GCS_CONNECT_TIMEOUT_MS))
        .with_timeout(Duration::from_millis(GCS_REQUEST_TIMEOUT_MS))
        .with_read_timeout(Duration::from_millis(GCS_REQUEST_TIMEOUT_MS))
}

fn no_inner_retry_config(timeout: Duration) -> RetryConfig {
    RetryConfig {
        max_retries: 0,
        retry_timeout: timeout,
        ..Default::default()
    }
}

fn validate_bucket(bucket: &str) -> Result<()> {
    let bytes = bucket.as_bytes();
    if bytes.len() < 3 || bytes.len() > 222 {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "gcs bucket name must be 3..=222 bytes",
        ));
    }
    let valid_edge = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let valid_char = |b: u8| valid_edge(b) || matches!(b, b'-' | b'_' | b'.');
    if !valid_edge(bytes[0])
        || !valid_edge(bytes[bytes.len() - 1])
        || !bytes.iter().copied().all(valid_char)
        || bucket.contains("..")
    {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "gcs bucket name contains invalid characters",
        ));
    }
    Ok(())
}

fn parse_object_path(key: &str) -> Result<ObjectPath> {
    if key.is_empty() || key.starts_with('/') || key.ends_with('/') {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "invalid object key",
        ));
    }
    let parsed = ObjectPath::parse(key)
        .map_err(|_| ErrorEnvelope::new(ErrorEnvelope::INVALID_REQUEST, "invalid object key"))?;
    if parsed.as_ref().is_empty() {
        return Err(ErrorEnvelope::new(
            ErrorEnvelope::INVALID_REQUEST,
            "invalid object key",
        ));
    }
    Ok(parsed)
}

fn map_basic_gcs_error(err: &object_store::Error) -> ErrorEnvelope {
    match err {
        object_store::Error::NotFound { .. } => {
            ErrorEnvelope::new(ErrorEnvelope::NOT_FOUND, "object was not found")
        }
        object_store::Error::InvalidPath { .. } => {
            ErrorEnvelope::new(ErrorEnvelope::INVALID_REQUEST, "invalid object key")
        }
        _ => ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, "object store request failed"),
    }
}

struct ObjectStoreGcs {
    client: object_store::gcp::GoogleCloudStorage,
}

impl ObjectStoreGcs {
    fn new_production(bucket: &str) -> Result<Self> {
        let client = GoogleCloudStorageBuilder::new()
            .with_bucket_name(bucket)
            .with_client_options(production_client_options())
            .with_retry(no_inner_retry_config(Duration::from_millis(
                GCS_REQUEST_TIMEOUT_MS,
            )))
            .build()
            .map_err(|_| {
                ErrorEnvelope::new(
                    ErrorEnvelope::UNAVAILABLE,
                    "gcs object store initialization failed",
                )
            })?;
        Ok(Self { client })
    }

    #[cfg(test)]
    fn new_loopback_stub(bucket: &str, base_url: &str, timeout: Duration) -> Result<Self> {
        let creds = Arc::new(object_store::StaticCredentialProvider::new(
            object_store::gcp::GcpCredential {
                bearer: "orion2-test-only-static-token".to_owned(),
            },
        ));
        let client_options = ClientOptions::new()
            .with_allow_http(true)
            .with_connect_timeout(timeout)
            .with_timeout(timeout)
            .with_read_timeout(timeout);
        let client = GoogleCloudStorageBuilder::new()
            .with_bucket_name(bucket)
            .with_base_url(base_url)
            .with_credentials(creds)
            .with_client_options(client_options)
            .with_retry(no_inner_retry_config(timeout))
            .build()
            .map_err(|_| {
                ErrorEnvelope::new(
                    ErrorEnvelope::UNAVAILABLE,
                    "gcs object store initialization failed",
                )
            })?;
        Ok(Self { client })
    }
}

#[async_trait]
impl GcsBackend for ObjectStoreGcs {
    async fn put_if_absent(&self, path: &ObjectPath, body: &[u8]) -> Result<PutOutcome> {
        match self
            .client
            .put_opts(
                path,
                PutPayload::from(body.to_vec()),
                PutOptions::from(PutMode::Create),
            )
            .await
        {
            Ok(_) => Ok(PutOutcome::Created),
            Err(
                object_store::Error::AlreadyExists { .. }
                | object_store::Error::Precondition { .. },
            ) => Ok(PutOutcome::Exists),
            Err(err) => Err(map_basic_gcs_error(&err)),
        }
    }

    async fn get(&self, path: &ObjectPath) -> Result<Vec<u8>> {
        let result = self
            .client
            .get(path)
            .await
            .map_err(|err| map_basic_gcs_error(&err))?;
        let bytes = result
            .bytes()
            .await
            .map_err(|err| map_basic_gcs_error(&err))?;
        Ok(bytes.to_vec())
    }

    async fn head_object(&self, path: &ObjectPath) -> Result<()> {
        self.client
            .head(path)
            .await
            .map(|_| ())
            .map_err(|err| map_basic_gcs_error(&err))
    }

    async fn delete(&self, path: &ObjectPath) -> Result<()> {
        match self.client.delete(path).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(err) => Err(map_basic_gcs_error(&err)),
        }
    }
}

/// Native Google Cloud Storage [`ObjectStore`] adapter.
///
/// Production code should wrap this in [`crate::RetryingStore`].
pub struct GcsStore {
    bucket: String,
    backend: Arc<dyn GcsBackend>,
}

impl fmt::Debug for GcsStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GcsStore")
            .field("bucket", &self.bucket)
            .finish()
    }
}

impl GcsStore {
    /// Constructs a production GCS store using `GoogleCloudStorageBuilder::new()`.
    pub fn new(config: GcsConfig) -> Result<Self> {
        validate_bucket(&config.bucket)?;
        let backend = ObjectStoreGcs::new_production(&config.bucket)?;
        Ok(Self {
            bucket: config.bucket,
            backend: Arc::new(backend),
        })
    }

    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    #[cfg(test)]
    fn with_backend(bucket: impl Into<String>, backend: Arc<dyn GcsBackend>) -> Result<Self> {
        let bucket = bucket.into();
        validate_bucket(&bucket)?;
        Ok(Self { bucket, backend })
    }

    #[cfg(test)]
    pub(crate) fn new_for_loopback_test(
        bucket: impl Into<String>,
        base_url: &str,
        timeout: Duration,
    ) -> Result<Self> {
        let bucket = bucket.into();
        validate_bucket(&bucket)?;
        let backend = ObjectStoreGcs::new_loopback_stub(&bucket, base_url, timeout)?;
        Ok(Self {
            bucket,
            backend: Arc::new(backend),
        })
    }
}

#[async_trait]
impl ObjectStore for GcsStore {
    async fn put_if_absent(&self, key: &str, body: &[u8]) -> Result<PutOutcome> {
        let path = parse_object_path(key)?;
        self.backend.put_if_absent(&path, body).await
    }

    async fn get(&self, key: &str) -> Result<Vec<u8>> {
        let path = parse_object_path(key)?;
        self.backend.get(&path).await
    }

    async fn head_object(&self, key: &str) -> Result<()> {
        let path = parse_object_path(key)?;
        self.backend.head_object(&path).await
    }

    async fn delete(&self, key: &str) -> Result<()> {
        let path = parse_object_path(key)?;
        self.backend.delete(&path).await
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use async_trait::async_trait;
    use object_store::path::Path as ObjectPath;
    use orion_contracts::error::{ErrorEnvelope, Result};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::{
        GCS_CONNECT_TIMEOUT_MS, GCS_REQUEST_TIMEOUT_MS, GcsBackend, GcsConfig, GcsStore,
        parse_object_path, production_client_options, validate_bucket,
    };
    use crate::constants::PUT_TIMEOUT_MS;
    use crate::store::{ObjectStore, PutOutcome};

    struct FakeGcsBackend {
        objects: Mutex<HashMap<String, Vec<u8>>>,
    }

    impl FakeGcsBackend {
        fn new() -> Self {
            Self {
                objects: Mutex::new(HashMap::new()),
            }
        }
    }

    #[async_trait]
    impl GcsBackend for FakeGcsBackend {
        async fn put_if_absent(&self, path: &ObjectPath, body: &[u8]) -> Result<PutOutcome> {
            let mut objects = self
                .objects
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let key = path.as_ref().to_owned();
            if objects.contains_key(&key) {
                return Ok(PutOutcome::Exists);
            }
            objects.insert(key, body.to_vec());
            Ok(PutOutcome::Created)
        }

        async fn get(&self, path: &ObjectPath) -> Result<Vec<u8>> {
            let objects = self
                .objects
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            objects
                .get(path.as_ref())
                .cloned()
                .ok_or_else(|| ErrorEnvelope::new(ErrorEnvelope::NOT_FOUND, "object was not found"))
        }

        async fn head_object(&self, path: &ObjectPath) -> Result<()> {
            let objects = self
                .objects
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if objects.contains_key(path.as_ref()) {
                Ok(())
            } else {
                Err(ErrorEnvelope::new(
                    ErrorEnvelope::NOT_FOUND,
                    "object was not found",
                ))
            }
        }

        async fn delete(&self, path: &ObjectPath) -> Result<()> {
            let mut objects = self
                .objects
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            objects.remove(path.as_ref());
            Ok(())
        }
    }

    #[tokio::test]
    async fn gcs_store_create_first_put_created_second_exists_preserves_body()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let store = GcsStore::with_backend("orion2-test-bucket", Arc::new(FakeGcsBackend::new()))?;
        let key = "environment/env-1/build/att-1/log/1.json";

        let first = store.put_if_absent(key, b"first-chunk-bytes").await?;
        assert_eq!(first, PutOutcome::Created);

        let second = store.put_if_absent(key, b"overwritten-bytes").await?;
        assert_eq!(second, PutOutcome::Exists);

        let stored = store.get(key).await?;
        assert_eq!(stored, b"first-chunk-bytes");

        // Sentinel and preflight dot-prefixed keys must also be accepted.
        assert_eq!(
            store.put_if_absent(".readiness/sentinel", b"ok").await?,
            PutOutcome::Created
        );
        assert_eq!(
            store.put_if_absent(".preflight/boot-1", b"probe").await?,
            PutOutcome::Created
        );
        Ok(())
    }

    #[tokio::test]
    async fn gcs_store_create_rejects_invalid_paths_and_buckets()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let store = GcsStore::with_backend("orion2-test-bucket", Arc::new(FakeGcsBackend::new()))?;
        for invalid_key in [
            "",
            "/",
            "/leading/slash",
            "trailing/slash/",
            "empty//segment",
            "../escape",
            "a/../b",
            "a/./b",
            "null\0byte",
        ] {
            assert!(
                parse_object_path(invalid_key).is_err(),
                "must reject invalid key {invalid_key:?}"
            );
            let put_err = store.put_if_absent(invalid_key, b"x").await;
            assert!(
                matches!(put_err, Err(ref err) if err.code() == ErrorEnvelope::INVALID_REQUEST),
                "put_if_absent must reject {invalid_key:?}"
            );
        }

        for invalid_bucket in [
            "",
            "ab",
            "UPPERCASE",
            "bad/bucket",
            "bad..bucket",
            "-leading-dash",
            "trailing-dash-",
            "bucket?query=1",
        ] {
            assert!(
                validate_bucket(invalid_bucket).is_err(),
                "must reject invalid bucket {invalid_bucket:?}"
            );
            let cfg_err = GcsStore::new(GcsConfig {
                bucket: invalid_bucket.to_owned(),
            });
            assert!(
                matches!(cfg_err, Err(ref err) if err.code() == ErrorEnvelope::INVALID_REQUEST),
                "GcsStore::new must reject {invalid_bucket:?}"
            );
        }

        let opts = production_client_options();
        assert_eq!(
            opts.get_config_value(&object_store::ClientConfigKey::AllowHttp)
                .as_deref(),
            Some("false")
        );
        let timeout_str = opts
            .get_config_value(&object_store::ClientConfigKey::Timeout)
            .ok_or("missing timeout in production ClientOptions")?;
        assert_eq!(timeout_str, format!("{}s", GCS_REQUEST_TIMEOUT_MS / 1_000));
        let connect_timeout_str = opts
            .get_config_value(&object_store::ClientConfigKey::ConnectTimeout)
            .ok_or("missing connect_timeout in production ClientOptions")?;
        assert_eq!(
            connect_timeout_str,
            format!("{}s", GCS_CONNECT_TIMEOUT_MS / 1_000)
        );
        const {
            assert!(GCS_REQUEST_TIMEOUT_MS < PUT_TIMEOUT_MS);
            assert!(GCS_CONNECT_TIMEOUT_MS < PUT_TIMEOUT_MS);
        }
        Ok(())
    }

    #[tokio::test]
    async fn gcs_store_retry_inner_retry_disabled_on_503()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let hits = Arc::new(AtomicUsize::new(0));
        let server_hits = Arc::clone(&hits);

        let server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                server_hits.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0_u8; 4096];
                let _ = stream.read(&mut buf).await;
                let response = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 11\r\nConnection: close\r\n\r\nunavailable";
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });

        let base_url = format!("http://{addr}");
        let store = GcsStore::new_for_loopback_test(
            "orion2-test-bucket",
            &base_url,
            Duration::from_millis(2_000),
        )?;
        let res = store
            .put_if_absent("environment/e/build/a/log/1.json", b"payload")
            .await;
        server.abort();

        assert!(res.is_err(), "503 response must return error");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "inner object_store retry must be disabled so 503 issues exactly one request"
        );
        Ok(())
    }
}
