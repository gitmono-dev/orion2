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
use futures_util::StreamExt as _;
use object_store::client::{HttpError, HttpErrorKind};
use object_store::gcp::GoogleCloudStorageBuilder;
use object_store::path::Path as ObjectPath;
use object_store::{
    ClientOptions, ObjectStore as _, ObjectStoreExt as _, PutMode, PutOptions, PutPayload,
    RetryConfig,
};
use orion_contracts::error::{ErrorEnvelope, Result};

use crate::constants::PUT_TIMEOUT_MS;
use crate::retry::STORE_TIMEOUT_MESSAGE;
use crate::store::{ObjectStore, PutOutcome};

/// Connect timeout for GCS HTTP requests (strictly below [`PUT_TIMEOUT_MS`]).
pub const GCS_CONNECT_TIMEOUT_MS: u64 = 2_000;
/// Request/read timeout for GCS HTTP requests (strictly below [`PUT_TIMEOUT_MS`]).
pub const GCS_REQUEST_TIMEOUT_MS: u64 = 4_000;
/// Hard upper bound on a single GCS object GET body (GC-10: no unbounded bodies).
/// Covers the largest JSON-encoded `MAX_CHUNK_BYTES` (64 KiB) log chunk and any manifest.
pub const GCS_MAX_GET_BYTES: usize = 1024 * 1024;

const _: () = assert!(GCS_CONNECT_TIMEOUT_MS < PUT_TIMEOUT_MS);
const _: () = assert!(GCS_REQUEST_TIMEOUT_MS < PUT_TIMEOUT_MS);

/// Pinned `object_store 0.14.1` non-2xx HTTP status diagnostic prefix.
const NON_2XX_STATUS_PREFIX: &str = "Server returned non-2xx status code: ";
/// Pinned `object_store 0.14.1` GCP credential-provider error prefixes.
const CREDENTIAL_ERROR_MARKERS: [&str; 5] = [
    "Error performing token request:",
    "Error getting token response body:",
    "Unable to open service account file",
    "Unable to decode service account file:",
    "Error encoding jwt payload:",
];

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

/// Validates a GCS bucket name (single source of truth shared across crates).
pub fn validate_gcs_bucket(bucket: &str) -> Result<()> {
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

fn parse_non_2xx_status(text: &str) -> Option<u16> {
    let idx = text.find(NON_2XX_STATUS_PREFIX)?;
    let rest = &text[idx + NON_2XX_STATUS_PREFIX.len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.len() != 3 {
        return None;
    }
    digits.parse::<u16>().ok()
}

fn map_http_status(status: u16) -> ErrorEnvelope {
    match status {
        404 => ErrorEnvelope::new(ErrorEnvelope::NOT_FOUND, "object was not found"),
        401 => ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, "http 401"),
        403 => ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, "http 403"),
        500..=599 => ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, format!("http {status}")),
        _ => ErrorEnvelope::new(ErrorEnvelope::INVALID_REQUEST, format!("http {status}")),
    }
}

/// Maps `object_store 0.14.1` errors into sanitized [`ErrorEnvelope`] values
/// compatible with [`crate::RetryingStore`].
///
/// Response bodies, credentials, URLs, and object contents are never included.
fn map_gcs_error(err: &object_store::Error) -> ErrorEnvelope {
    match err {
        object_store::Error::NotFound { .. } => {
            return ErrorEnvelope::new(ErrorEnvelope::NOT_FOUND, "object was not found");
        }
        object_store::Error::Unauthenticated { .. } => {
            return ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, "http 401");
        }
        object_store::Error::PermissionDenied { .. } => {
            return ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, "http 403");
        }
        object_store::Error::InvalidPath { .. } => {
            return ErrorEnvelope::new(ErrorEnvelope::INVALID_REQUEST, "invalid object key");
        }
        _ => {}
    }

    let mut saw_credential_error = false;
    let mut credential_5xx: Option<u16> = None;
    let mut cursor: Option<&(dyn std::error::Error + 'static)> = Some(err);
    while let Some(current) = cursor {
        if let Some(http_err) = current.downcast_ref::<HttpError>()
            && http_err.kind() == HttpErrorKind::Timeout
        {
            return ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, STORE_TIMEOUT_MESSAGE);
        }
        let rendered = current.to_string();
        if CREDENTIAL_ERROR_MARKERS
            .iter()
            .any(|marker| rendered.contains(marker))
        {
            saw_credential_error = true;
        }
        if let Some(status) = parse_non_2xx_status(&rendered) {
            if !saw_credential_error {
                return map_http_status(status);
            }
            if (500..=599).contains(&status) && credential_5xx.is_none() {
                credential_5xx = Some(status);
            }
        }
        cursor = current.source();
    }

    if saw_credential_error {
        if let Some(status) = credential_5xx {
            return ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, format!("http {status}"));
        }
        return ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, "gcs credential request failed");
    }

    ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, "object store request failed")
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
    fn new_loopback_stub(
        bucket: &str,
        base_url: &str,
        timeout: Duration,
        bearer: &str,
    ) -> Result<Self> {
        let creds = Arc::new(object_store::StaticCredentialProvider::new(
            object_store::gcp::GcpCredential {
                bearer: bearer.to_owned(),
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

async fn collect_bounded_stream<S, B>(mut stream: S, max_bytes: usize) -> Result<Vec<u8>>
where
    S: futures_util::Stream<Item = object_store::Result<B>> + Unpin,
    B: AsRef<[u8]>,
{
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|err| map_gcs_error(&err))?;
        let slice = chunk.as_ref();
        if out.len().saturating_add(slice.len()) > max_bytes {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "object exceeds maximum read size",
            ));
        }
        out.extend_from_slice(slice);
    }
    Ok(out)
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
            Err(err) => Err(map_gcs_error(&err)),
        }
    }

    async fn get(&self, path: &ObjectPath) -> Result<Vec<u8>> {
        let result = self
            .client
            .get(path)
            .await
            .map_err(|err| map_gcs_error(&err))?;
        let max_bytes = u64::try_from(GCS_MAX_GET_BYTES).unwrap_or(u64::MAX);
        if result.meta.size > max_bytes
            || result.range.end.saturating_sub(result.range.start) > max_bytes
        {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "object exceeds maximum read size",
            ));
        }
        collect_bounded_stream(result.into_stream(), GCS_MAX_GET_BYTES).await
    }

    async fn head_object(&self, path: &ObjectPath) -> Result<()> {
        self.client
            .head(path)
            .await
            .map(|_| ())
            .map_err(|err| map_gcs_error(&err))
    }

    async fn delete(&self, path: &ObjectPath) -> Result<()> {
        match self.client.delete(path).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(err) => Err(map_gcs_error(&err)),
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
        validate_gcs_bucket(&config.bucket)?;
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
        validate_gcs_bucket(&bucket)?;
        Ok(Self { bucket, backend })
    }

    #[cfg(test)]
    pub(crate) fn new_for_loopback_test(
        bucket: impl Into<String>,
        base_url: &str,
        timeout: Duration,
    ) -> Result<Self> {
        Self::new_for_loopback_test_with_bearer(
            bucket,
            base_url,
            timeout,
            "orion2-test-only-static-token",
        )
    }

    #[cfg(test)]
    pub(crate) fn new_for_loopback_test_with_bearer(
        bucket: impl Into<String>,
        base_url: &str,
        timeout: Duration,
        bearer: &str,
    ) -> Result<Self> {
        let bucket = bucket.into();
        validate_gcs_bucket(&bucket)?;
        let backend = ObjectStoreGcs::new_loopback_stub(&bucket, base_url, timeout, bearer)?;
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
        parse_non_2xx_status, parse_object_path, production_client_options, validate_gcs_bucket,
    };
    use crate::constants::PUT_TIMEOUT_MS;
    use crate::retry::{
        RetryingStore, STORE_TIMEOUT_MESSAGE, StoreRetryClass, classify_store_retry,
    };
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

    #[derive(Clone, Debug)]
    struct RecordedRequest {
        method: String,
        target: String,
        headers: HashMap<String, String>,
    }

    enum StubAction {
        Memory,
        FixedStatus {
            status_line: &'static str,
            body: &'static str,
        },
        StallHeaders(Duration),
        StallBody(Duration),
        OversizedDeclared(usize),
        OversizedChunked(usize),
    }

    struct StubServer {
        base_url: String,
        hits: Arc<AtomicUsize>,
        requests: Arc<Mutex<Vec<RecordedRequest>>>,
        handle: tokio::task::JoinHandle<()>,
    }

    impl Drop for StubServer {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    async fn read_http_request(
        stream: &mut tokio::net::TcpStream,
    ) -> std::io::Result<Option<(RecordedRequest, Vec<u8>)>> {
        let mut raw = Vec::new();
        let mut buf = [0_u8; 4096];
        let header_end = loop {
            let n = stream.read(&mut buf).await?;
            if n == 0 {
                return Ok(None);
            }
            raw.extend_from_slice(&buf[..n]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };

        let header_text = String::from_utf8_lossy(&raw[..header_end - 4]).into_owned();
        let mut lines = header_text.split("\r\n");
        let Some(request_line) = lines.next() else {
            return Ok(None);
        };
        let mut parts = request_line.split_whitespace();
        let Some(method) = parts.next().map(str::to_owned) else {
            return Ok(None);
        };
        let Some(target) = parts.next().map(str::to_owned) else {
            return Ok(None);
        };
        let mut headers = HashMap::new();
        for line in lines {
            if let Some((name, value)) = line.split_once(':') {
                headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
            }
        }
        let content_length: usize = headers
            .get("content-length")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        while raw.len() < header_end + content_length {
            let n = stream.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
        }
        let body = raw[header_end..(header_end + content_length).min(raw.len())].to_vec();
        Ok(Some((
            RecordedRequest {
                method,
                target,
                headers,
            },
            body,
        )))
    }

    async fn spawn_stub(action: StubAction) -> std::io::Result<StubServer> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let hits = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let objects: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
        let action = Arc::new(action);

        let srv_hits = Arc::clone(&hits);
        let srv_requests = Arc::clone(&requests);
        let srv_objects = Arc::clone(&objects);
        let srv_action = Arc::clone(&action);

        let handle = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let hits = Arc::clone(&srv_hits);
                let requests = Arc::clone(&srv_requests);
                let objects = Arc::clone(&srv_objects);
                let action = Arc::clone(&srv_action);
                tokio::spawn(async move {
                    let Ok(Some((req, body))) = read_http_request(&mut stream).await else {
                        return;
                    };
                    hits.fetch_add(1, Ordering::SeqCst);
                    requests
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(req.clone());

                    match action.as_ref() {
                        StubAction::FixedStatus { status_line, body } => {
                            let response = format!(
                                "HTTP/1.1 {status_line}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(response.as_bytes()).await;
                        }
                        StubAction::StallHeaders(delay) => {
                            tokio::time::sleep(*delay).await;
                        }
                        StubAction::StallBody(delay) => {
                            let headers = concat!(
                                "HTTP/1.1 200 OK\r\n",
                                "ETag: \"stub-etag\"\r\n",
                                "Last-Modified: Thu, 03 Dec 2026 00:00:00 GMT\r\n",
                                "x-goog-generation: 1\r\n",
                                "Content-Length: 100\r\n",
                                "Connection: close\r\n\r\n",
                                "part"
                            );
                            let _ = stream.write_all(headers.as_bytes()).await;
                            let _ = stream.flush().await;
                            tokio::time::sleep(*delay).await;
                        }
                        StubAction::OversizedDeclared(declared) => {
                            let headers = format!(
                                "HTTP/1.1 200 OK\r\n\
                                 ETag: \"stub-etag\"\r\n\
                                 Last-Modified: Thu, 03 Dec 2026 00:00:00 GMT\r\n\
                                 x-goog-generation: 1\r\n\
                                 Content-Length: {declared}\r\n\
                                 Connection: close\r\n\r\n"
                            );
                            let _ = stream.write_all(headers.as_bytes()).await;
                            let _ = stream.flush().await;
                        }
                        StubAction::OversizedChunked(total_bytes) => {
                            let headers = concat!(
                                "HTTP/1.1 200 OK\r\n",
                                "ETag: \"stub-etag\"\r\n",
                                "Last-Modified: Thu, 03 Dec 2026 00:00:00 GMT\r\n",
                                "x-goog-generation: 1\r\n",
                                "Transfer-Encoding: chunked\r\n",
                                "Connection: close\r\n\r\n",
                            );
                            let _ = stream.write_all(headers.as_bytes()).await;
                            let chunk = vec![b'x'; 65_536];
                            let mut sent = 0usize;
                            while sent < *total_bytes {
                                let n = chunk.len().min(*total_bytes - sent);
                                let prefix = format!("{n:x}\r\n");
                                if stream.write_all(prefix.as_bytes()).await.is_err()
                                    || stream.write_all(&chunk[..n]).await.is_err()
                                    || stream.write_all(b"\r\n").await.is_err()
                                {
                                    break;
                                }
                                sent += n;
                            }
                            let _ = stream.write_all(b"0\r\n\r\n").await;
                            let _ = stream.flush().await;
                        }
                        StubAction::Memory => {
                            let response: Vec<u8> = {
                                let mut store = objects
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                                match req.method.as_str() {
                                    "PUT" => {
                                        let create_only = req
                                            .headers
                                            .get("x-goog-if-generation-match")
                                            .map(|v| v == "0")
                                            .unwrap_or(false);
                                        if create_only && store.contains_key(&req.target) {
                                            b"HTTP/1.1 412 Precondition Failed\r\nContent-Length: 19\r\nConnection: close\r\n\r\nprecondition failed".to_vec()
                                        } else {
                                            store.insert(req.target.clone(), body);
                                            concat!(
                                                "HTTP/1.1 200 OK\r\n",
                                                "ETag: \"stub-etag\"\r\n",
                                                "x-goog-generation: 1\r\n",
                                                "Content-Length: 0\r\n",
                                                "Connection: close\r\n\r\n"
                                            )
                                            .as_bytes()
                                            .to_vec()
                                        }
                                    }
                                    "GET" => {
                                        if let Some(data) = store.get(&req.target) {
                                            let mut resp = format!(
                                                "HTTP/1.1 200 OK\r\nETag: \"stub-etag\"\r\nLast-Modified: Thu, 03 Dec 2026 00:00:00 GMT\r\nx-goog-generation: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                                data.len()
                                            )
                                            .into_bytes();
                                            resp.extend_from_slice(data);
                                            resp
                                        } else {
                                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot found".to_vec()
                                        }
                                    }
                                    "HEAD" => {
                                        if let Some(data) = store.get(&req.target) {
                                            format!(
                                                "HTTP/1.1 200 OK\r\nETag: \"stub-etag\"\r\nLast-Modified: Thu, 03 Dec 2026 00:00:00 GMT\r\nx-goog-generation: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                                data.len()
                                            )
                                            .into_bytes()
                                        } else {
                                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
                                        }
                                    }
                                    "DELETE" => {
                                        if store.remove(&req.target).is_some() {
                                            b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
                                        } else {
                                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot found".to_vec()
                                        }
                                    }
                                    _ => {
                                        b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
                                    }
                                }
                            };
                            let _ = stream.write_all(&response).await;
                        }
                    }
                    let _ = stream.shutdown().await;
                });
            }
        });

        Ok(StubServer {
            base_url: format!("http://{addr}"),
            hits,
            requests,
            handle,
        })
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
                validate_gcs_bucket(invalid_bucket).is_err(),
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
        let stub = spawn_stub(StubAction::FixedStatus {
            status_line: "503 Service Unavailable",
            body: "service-unavailable-body-canary",
        })
        .await?;

        let store = GcsStore::new_for_loopback_test(
            "orion2-test-bucket",
            &stub.base_url,
            Duration::from_millis(2_000),
        )?;
        let res = store
            .put_if_absent("environment/e/build/a/log/1.json", b"payload")
            .await;

        let Err(err) = res else {
            return Err("503 response must return error".into());
        };
        assert_eq!(err.code(), ErrorEnvelope::UNAVAILABLE);
        assert_eq!(err.error.message, "http 503");
        assert_eq!(
            stub.hits.load(Ordering::SeqCst),
            1,
            "inner object_store retry must be disabled so 503 issues exactly one request"
        );
        Ok(())
    }

    #[tokio::test]
    async fn gcs_store_read_delete_roundtrip_header_and_404_semantics()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let stub = spawn_stub(StubAction::Memory).await?;
        let store = GcsStore::new_for_loopback_test(
            "orion2-test-bucket",
            &stub.base_url,
            Duration::from_millis(2_000),
        )?;
        let key = "environment/e1/build/a1/log/1.json";

        // Missing object: get/head return NOT_FOUND; delete is idempotent Ok(()).
        let get_missing = store.get(key).await;
        assert!(
            matches!(get_missing, Err(ref err) if err.code() == ErrorEnvelope::NOT_FOUND),
            "get on missing object must return NOT_FOUND, got {get_missing:?}"
        );
        let head_missing = store.head_object(key).await;
        assert!(
            matches!(head_missing, Err(ref err) if err.code() == ErrorEnvelope::NOT_FOUND),
            "head_object on missing object must return NOT_FOUND, got {head_missing:?}"
        );
        store.delete(key).await?;

        // First PUT creates object and sends x-goog-if-generation-match: 0.
        assert_eq!(
            store.put_if_absent(key, b"original-log-chunk").await?,
            PutOutcome::Created
        );
        // Second PUT hits 412 -> Exists and preserves original body.
        assert_eq!(
            store.put_if_absent(key, b"mutated-log-chunk").await?,
            PutOutcome::Exists
        );

        let recorded = stub
            .requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let put_requests: Vec<&RecordedRequest> =
            recorded.iter().filter(|r| r.method == "PUT").collect();
        assert_eq!(put_requests.len(), 2);
        for req in put_requests {
            assert_eq!(
                req.headers
                    .get("x-goog-if-generation-match")
                    .map(String::as_str),
                Some("0"),
                "Create PUT must carry x-goog-if-generation-match: 0"
            );
        }

        // get and head_object succeed and return original bytes.
        store.head_object(key).await?;
        assert_eq!(store.get(key).await?, b"original-log-chunk");

        // delete removes object; subsequent get/head return NOT_FOUND; second delete is Ok(()).
        store.delete(key).await?;
        assert!(matches!(
            store.get(key).await,
            Err(ref err) if err.code() == ErrorEnvelope::NOT_FOUND
        ));
        assert!(matches!(
            store.head_object(key).await,
            Err(ref err) if err.code() == ErrorEnvelope::NOT_FOUND
        ));
        store.delete(key).await?;
        Ok(())
    }

    #[tokio::test]
    async fn gcs_store_error_maps_5xx_timeout_401_403_and_redacts_secrets()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let bearer_canary = "secret-bearer-token-canary-987654321";
        let body_canary = "sensitive-upstream-response-body-canary";

        // 503 -> UNAVAILABLE "http 503", retryable by outer RetryingStore.
        let stub_503 = spawn_stub(StubAction::FixedStatus {
            status_line: "503 Service Unavailable",
            body: body_canary,
        })
        .await?;
        let store_503 = GcsStore::new_for_loopback_test_with_bearer(
            "orion2-test-bucket",
            &stub_503.base_url,
            Duration::from_millis(2_000),
            bearer_canary,
        )?;
        let debug_str = format!("{store_503:?}");
        assert!(debug_str.contains("orion2-test-bucket"));
        assert!(!debug_str.contains(bearer_canary));

        let Err(err_503) = store_503.get("k").await else {
            return Err("expected 503 error".into());
        };
        assert_eq!(err_503.code(), ErrorEnvelope::UNAVAILABLE);
        assert_eq!(err_503.error.message, "http 503");
        assert_eq!(classify_store_retry(&err_503), StoreRetryClass::Http5xx);
        let serialized_503 = format!("{err_503:?} {err_503}");
        assert!(!serialized_503.contains(body_canary));
        assert!(!serialized_503.contains(bearer_canary));

        // 401 -> UNAVAILABLE "http 401", NOT retried by RetryingStore.
        let stub_401 = spawn_stub(StubAction::FixedStatus {
            status_line: "401 Unauthorized",
            body: body_canary,
        })
        .await?;
        let store_401 = GcsStore::new_for_loopback_test_with_bearer(
            "orion2-test-bucket",
            &stub_401.base_url,
            Duration::from_millis(2_000),
            bearer_canary,
        )?;
        let retrying_401 = RetryingStore::new(store_401);
        let Err(err_401) = retrying_401.head_object(".readiness/sentinel").await else {
            return Err("expected 401 error".into());
        };
        assert_eq!(err_401.code(), ErrorEnvelope::UNAVAILABLE);
        assert_eq!(err_401.error.message, "http 401");
        assert_eq!(classify_store_retry(&err_401), StoreRetryClass::NoRetry);
        assert_eq!(
            stub_401.hits.load(Ordering::SeqCst),
            1,
            "401 must not be retried"
        );
        let serialized_401 = format!("{err_401:?} {err_401}");
        assert!(!serialized_401.contains(body_canary));
        assert!(!serialized_401.contains(bearer_canary));

        // 403 -> UNAVAILABLE "http 403", NOT retried by RetryingStore.
        let stub_403 = spawn_stub(StubAction::FixedStatus {
            status_line: "403 Forbidden",
            body: body_canary,
        })
        .await?;
        let store_403 = GcsStore::new_for_loopback_test_with_bearer(
            "orion2-test-bucket",
            &stub_403.base_url,
            Duration::from_millis(2_000),
            bearer_canary,
        )?;
        let retrying_403 = RetryingStore::new(store_403);
        let Err(err_403) = retrying_403.get("k").await else {
            return Err("expected 403 error".into());
        };
        assert_eq!(err_403.code(), ErrorEnvelope::UNAVAILABLE);
        assert_eq!(err_403.error.message, "http 403");
        assert_eq!(classify_store_retry(&err_403), StoreRetryClass::NoRetry);
        assert_eq!(
            stub_403.hits.load(Ordering::SeqCst),
            1,
            "403 must not be retried"
        );
        let serialized_403 = format!("{err_403:?} {err_403}");
        assert!(!serialized_403.contains(body_canary));
        assert!(!serialized_403.contains(bearer_canary));

        // Header stall -> UNAVAILABLE STORE_TIMEOUT_MESSAGE, retryable Timeout.
        let stub_stall = spawn_stub(StubAction::StallHeaders(Duration::from_secs(5))).await?;
        let store_stall = GcsStore::new_for_loopback_test_with_bearer(
            "orion2-test-bucket",
            &stub_stall.base_url,
            Duration::from_millis(150),
            bearer_canary,
        )?;
        let Err(err_stall) = store_stall.put_if_absent("k", b"payload").await else {
            return Err("expected timeout error on header stall".into());
        };
        assert_eq!(err_stall.code(), ErrorEnvelope::UNAVAILABLE);
        assert_eq!(err_stall.error.message, STORE_TIMEOUT_MESSAGE);
        assert_eq!(classify_store_retry(&err_stall), StoreRetryClass::Timeout);
        assert_eq!(
            stub_stall.hits.load(Ordering::SeqCst),
            1,
            "inner retry must stay disabled on stall"
        );

        // Body stall on GET -> UNAVAILABLE STORE_TIMEOUT_MESSAGE.
        let stub_body_stall = spawn_stub(StubAction::StallBody(Duration::from_secs(5))).await?;
        let store_body_stall = GcsStore::new_for_loopback_test_with_bearer(
            "orion2-test-bucket",
            &stub_body_stall.base_url,
            Duration::from_millis(150),
            bearer_canary,
        )?;
        let Err(err_body_stall) = store_body_stall.get("k").await else {
            return Err("expected timeout error on body stall".into());
        };
        assert_eq!(err_body_stall.code(), ErrorEnvelope::UNAVAILABLE);
        assert_eq!(err_body_stall.error.message, STORE_TIMEOUT_MESSAGE);
        assert_eq!(
            classify_store_retry(&err_body_stall),
            StoreRetryClass::Timeout
        );

        // Status parser sanity check.
        assert_eq!(
            parse_non_2xx_status("Server returned non-2xx status code: 502 Bad Gateway: oops"),
            Some(502)
        );
        assert_eq!(
            parse_non_2xx_status("Server returned non-2xx status code: 500"),
            Some(500)
        );
        assert_eq!(parse_non_2xx_status("unrelated error"), None);

        // Credential/token-endpoint errors must never be misclassified as object NOT_FOUND
        // or INVALID_REQUEST even when the metadata/OAuth endpoint returned 404 or 400.
        #[derive(Debug)]
        struct SyntheticErr(&'static str);
        impl std::fmt::Display for SyntheticErr {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.0)
            }
        }
        impl std::error::Error for SyntheticErr {}

        for token_err_text in [
            "Error performing token request: Server returned non-2xx status code: 404 Not Found: secret-token-canary",
            "Error getting token response body: Server returned non-2xx status code: 400 Bad Request: secret-token-canary",
            "Unable to open service account file from /secret/path: permission denied",
            "Unable to decode service account file: invalid json secret-token-canary",
            "Error encoding jwt payload: secret-token-canary",
        ] {
            let synthetic = object_store::Error::Generic {
                store: "GCS",
                source: Box::new(SyntheticErr(token_err_text)),
            };
            let mapped = super::map_gcs_error(&synthetic);
            assert_eq!(mapped.code(), ErrorEnvelope::UNAVAILABLE);
            assert_eq!(mapped.error.message, "gcs credential request failed");
            assert_eq!(classify_store_retry(&mapped), StoreRetryClass::NoRetry);
            let serialized = format!("{mapped:?} {mapped}");
            assert!(!serialized.contains("secret-token-canary"));
            assert!(!serialized.contains("/secret/path"));
        }

        // Transient 5xx from metadata/OAuth token endpoint stays retryable via RetryingStore.
        let transient_token_503 = object_store::Error::Generic {
            store: "GCS",
            source: Box::new(SyntheticErr(
                "Error performing token request: Server returned non-2xx status code: 503 Service Unavailable: secret-token-canary",
            )),
        };
        let mapped_token_503 = super::map_gcs_error(&transient_token_503);
        assert_eq!(mapped_token_503.code(), ErrorEnvelope::UNAVAILABLE);
        assert_eq!(mapped_token_503.error.message, "http 503");
        assert_eq!(
            classify_store_retry(&mapped_token_503),
            StoreRetryClass::Http5xx
        );
        assert!(
            !format!("{mapped_token_503:?} {mapped_token_503}").contains("secret-token-canary")
        );

        // GC-10: Oversized GET responses (declared Content-Length or chunked stream) fail closed.
        let stub_oversized_declared =
            spawn_stub(StubAction::OversizedDeclared(super::GCS_MAX_GET_BYTES + 1)).await?;
        let store_oversized_declared = GcsStore::new_for_loopback_test_with_bearer(
            "orion2-test-bucket",
            &stub_oversized_declared.base_url,
            Duration::from_millis(2_000),
            bearer_canary,
        )?;
        let Err(err_declared) = store_oversized_declared.get("k").await else {
            return Err("expected oversized declared body rejection".into());
        };
        assert_eq!(err_declared.code(), ErrorEnvelope::INVALID_REQUEST);
        assert_eq!(
            classify_store_retry(&err_declared),
            StoreRetryClass::NoRetry
        );

        // Chunked response without Content-Length is rejected by object_store 0.14.1 header
        // validation as non-retryable UNAVAILABLE before body reads (no unbounded buffering).
        let stub_oversized_chunked = spawn_stub(StubAction::OversizedChunked(
            super::GCS_MAX_GET_BYTES + 4096,
        ))
        .await?;
        let store_oversized_chunked = GcsStore::new_for_loopback_test_with_bearer(
            "orion2-test-bucket",
            &stub_oversized_chunked.base_url,
            Duration::from_millis(2_000),
            bearer_canary,
        )?;
        let Err(err_chunked) = store_oversized_chunked.get("k").await else {
            return Err("expected oversized chunked body rejection".into());
        };
        assert_eq!(err_chunked.code(), ErrorEnvelope::UNAVAILABLE);
        assert_eq!(classify_store_retry(&err_chunked), StoreRetryClass::NoRetry);

        // Stream accumulator enforces the byte cap even if headers lied about body length.
        let bounded_ok = super::collect_bounded_stream(
            futures_util::stream::iter([Ok(&b"abcd"[..]), Ok(&b"ef"[..])]),
            6,
        )
        .await?;
        assert_eq!(bounded_ok, b"abcdef");
        let Err(err_stream_cap) = super::collect_bounded_stream(
            futures_util::stream::iter([Ok(&b"abcd"[..]), Ok(&b"efg"[..])]),
            6,
        )
        .await
        else {
            return Err("expected stream cap rejection".into());
        };
        assert_eq!(err_stream_cap.code(), ErrorEnvelope::INVALID_REQUEST);
        assert_eq!(
            classify_store_retry(&err_stream_cap),
            StoreRetryClass::NoRetry
        );
        Ok(())
    }
}
