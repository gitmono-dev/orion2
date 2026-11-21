use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use rustls::{ClientConfig, RootCertStore};
use rustls_pki_types::CertificateDer;
use rustls_pki_types::pem::PemObject;
use thiserror::Error;

pub const MAX_CA_FILE_BYTES: usize = 256 * 1024;

#[derive(Debug, Error)]
pub enum TlsError {
    #[error("failed to read custom CA file: {0}")]
    CaRead(&'static str),
    #[error("failed to parse custom CA PEM certificates")]
    CaParse,
    #[error("custom CA file contained no certificates")]
    EmptyCaBundle,
    #[error("failed to build rustls client configuration")]
    ClientConfig,
}

/// Builds a rustls `ClientConfig` from an explicit custom CA PEM bundle.
/// When no custom CA file is configured, `tokio-tungstenite`'s `rustls-tls-native-roots`
/// connector is used directly for `wss://` connections.
pub fn build_client_tls_config(
    ca_file: Option<&Path>,
) -> Result<Option<Arc<ClientConfig>>, TlsError> {
    let Some(path) = ca_file else {
        return Ok(None);
    };
    let bytes = read_bounded_ca_file(path)?;
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&bytes)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| TlsError::CaParse)?;
    if certs.is_empty() {
        return Err(TlsError::EmptyCaBundle);
    }
    let mut roots = RootCertStore::empty();
    let (added, _ignored) = roots.add_parsable_certificates(certs);
    if added == 0 {
        return Err(TlsError::EmptyCaBundle);
    }

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| TlsError::ClientConfig)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Some(Arc::new(config)))
}

fn read_bounded_ca_file(path: &Path) -> Result<Vec<u8>, TlsError> {
    let file = File::open(path).map_err(|_| TlsError::CaRead("cannot open CA file"))?;
    let mut buf = Vec::new();
    let limit = u64::try_from(MAX_CA_FILE_BYTES)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|_| TlsError::CaRead("cannot read CA file"))?;
    if buf.is_empty() {
        return Err(TlsError::EmptyCaBundle);
    }
    if buf.len() > MAX_CA_FILE_BYTES {
        return Err(TlsError::CaRead("CA file exceeds 256 KiB limit"));
    }
    Ok(buf)
}
