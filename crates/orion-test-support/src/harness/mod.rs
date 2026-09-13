//! Harness APIs: deterministic IDs/payloads and isolated test-infra sessions.

mod generator;
mod infra;

pub use generator::{GeneratedContracts, Generator, Seed, seed_mix};
pub use infra::{
    InfraError, InfraSession, PostgresConnectUrl, ScratchObject, postgres_connect_url,
};
