# orion-contracts

Shared `orion.v1` contract crate for orion2.

This crate is the single source for DTO, error envelope, JSON Schema, OpenAPI,
and wire fixtures. It does not implement servers, JWT middleware, queues, or
adapters.

## Surfaces

- Schema helper: `schema_version()` / `validate_schema_version`
- HTTP: `GET /v1/health`, `POST /v1/tasks`, `GET /v1/tasks/{task_id}`,
  `POST /v1/tasks/{task_id}/retry`, `GET /v1/attempts/{attempt_id}/logs` (SSE),
  `GET /v1/attempts/{attempt_id}/targets`, `GET /v1/workers` (WebSocket)
- Error envelope
- WS: `register`, `heartbeat`, `task`, `ack`, `output`, `complete`, `target_status`
- SSE: `log.chunk`, `log.complete` with cursor/sequence
- JWT claims: `iss`, `aud`, `sub`, `environment_id`, `scope`, `exp`, `nbf`, `jti`
- JWT policies: `TEST_JWT_POLICY`, `SERVER_HTTP_JWT_POLICY`, `SERVER_RUNNER_JWT_POLICY`
- Object key: `environment/{id}/build/{attempt}/log/{sequence}.json`
- Image object key: `environment/{environment_id}/image/{image_id}/sha256/{hex64}`

Fixtures live in `fixtures/`. JSON Schema and OpenAPI snapshots live in `snapshots/`.
Inventory metadata is `INVENTORY`. These contracts are not Mega `/v2` compatible.
