# orion-contracts

Shared `orion.v1` contract crate for orion2.

This crate is the single source for schema version helpers and the error/result
envelope. HTTP, WebSocket, SSE, JWT, and object-key wire types are added by
later PT-01 cards; this crate does not implement services, queues, or adapters.

## PT01-01 surface

- `orion_contracts::schema_version()` returns the frozen `orion.v1` namespace
  and schema version.
- `orion_contracts::ErrorEnvelope` is the shared fail-closed error shape.
- `orion_contracts::Result<T>` is the crate result alias.

Do not add Mega path dependencies, domain repositories, PostgreSQL, or
production credentials here.
