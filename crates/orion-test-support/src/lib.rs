//! Deterministic test harness, fake worker, and fake VM adapter for PT-01.
//!
//! This crate does not implement domain schema or production adapters.

#![deny(unsafe_code)]

pub mod fake_vm;
pub mod fake_worker;
pub mod harness;

pub use fake_vm::{FakeVmAdapter, FakeVmId, FakeVmStatus};
pub use fake_worker::{FakeWorker, FakeWorkerEvent, VirtualClock};
pub use harness::{
    GeneratedContracts, Generator, InfraError, InfraSession, PostgresConnectUrl, S3Connect,
    ScratchObject, Seed, postgres_connect_url, s3_connect, seed_mix,
};

/// Encode `claims` as an HS256 compact JWS.
///
/// `secret` must be at least 32 bytes. The returned string is header, payload,
/// and signature separated by `.`.
pub fn encode_test_jwt(
    secret: &str,
    claims: &orion_contracts::JwtClaims,
) -> Result<String, InfraError> {
    if secret.len() < 32 {
        return Err(InfraError::from_message(
            "jwt hmac secret must be at least 32 bytes",
        ));
    }
    let header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256);
    let key = jsonwebtoken::EncodingKey::from_secret(secret.as_bytes());
    jsonwebtoken::encode(&header, claims, &key)
        .map_err(|_| InfraError::from_message("jwt encode failed"))
}
