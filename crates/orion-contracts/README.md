# orion-contracts

Shared `orion.v1` contract crate for orion2.

This crate is the single source for DTO, error envelope, JSON Schema, OpenAPI,
and wire fixtures. It does not implement servers, JWT middleware, queues, or
adapters.

## Surfaces

- Schema helper: `schema_version()` / `validate_schema_version`
- HTTP: health, task create/get/retry, attempt logs/targets, and worker upgrade contracts
- Error envelope
- WS: `register`, `heartbeat`, `task`, `ack`, `output`, `complete`, `target_status`
- SSE: `log.chunk`, `log.complete` with cursor/sequence and `text/event-stream` OpenAPI content
- JWT claims and scheduler, server HTTP, and server runner policies
- Object key: `environment/{id}/build/{attempt}/log/{sequence}.json`
- Image object key: `environment/{environment_id}/image/{image_id}/sha256/{hex64}`

Fixtures live in `fixtures/`. JSON Schema and OpenAPI snapshots live in `snapshots/`.
Inventory metadata is `INVENTORY`. These contracts are not Mega `/v2` compatible.
