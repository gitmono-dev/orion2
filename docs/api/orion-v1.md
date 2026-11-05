# orion.v1 API contract

Owner: `orion-contracts`  
Schema namespace: `orion.v1`  
Schema version: `1`  
Compatibility: **not** Mega `/v2`

This crate is the single source for DTO, JSON Schema, OpenAPI, and fixtures.
Servers and MegaUI consume these types; they must not fork wire JSON.

| ID | Surface | Success fixture | Rejection fixture | Snapshot | Test target |
|---|---|---|---|---|---|
| http.post.v1.tasks | `POST /v1/tasks` | `fixtures/http/task.create.success.json` | `fixtures/http/task.create.rejection.empty-targets.json` | `snapshots/schema.http.task-create-request.json` | `wire_fixtures` |
| error.envelope | error envelope | `fixtures/error/envelope.success.json` | `fixtures/error/envelope.rejection.missing-code.json` | `snapshots/schema.error-envelope.json` | `schema_snapshot` |
| error.conflict | persistence conflict | `fixtures/error/conflict.success.json` | `fixtures/error/envelope.rejection.missing-code.json` | `snapshots/schema.error-envelope.json` | `rejection_cases` |
| error.not_found | persistence not found | `fixtures/error/not_found.success.json` | `fixtures/error/envelope.rejection.missing-code.json` | `snapshots/schema.error-envelope.json` | `rejection_cases` |
| error.stale_lease | stale lease | `fixtures/error/stale_lease.success.json` | `fixtures/error/envelope.rejection.missing-code.json` | `snapshots/schema.error-envelope.json` | `rejection_cases` |
| error.unavailable | storage/timeout/hub lag | `fixtures/error/unavailable.success.json` | `fixtures/error/envelope.rejection.missing-code.json` | `snapshots/schema.error-envelope.json` | `rejection_cases` |
| ws.register | WS register | `fixtures/ws/register.success.json` | `fixtures/ws/unknown-type.rejection.json` | `snapshots/schema.ws-message.json` | `wire_fixtures` |
| ws.heartbeat | WS heartbeat | `fixtures/ws/heartbeat.success.json` | `fixtures/ws/unknown-type.rejection.json` | `snapshots/schema.ws-message.json` | `wire_fixtures` |
| ws.task | WS task | `fixtures/ws/task.success.json` | `fixtures/ws/unknown-type.rejection.json` | `snapshots/schema.ws-message.json` | `wire_fixtures` |
| ws.ack | WS ack | `fixtures/ws/ack.success.json` | `fixtures/ws/unknown-type.rejection.json` | `snapshots/schema.ws-message.json` | `wire_fixtures` |
| ws.output | WS output | `fixtures/ws/output.success.json` | `fixtures/ws/unknown-type.rejection.json` | `snapshots/schema.ws-message.json` | `wire_fixtures` |
| ws.complete | WS complete | `fixtures/ws/complete.success.json` | `fixtures/ws/unknown-type.rejection.json` | `snapshots/schema.ws-message.json` | `wire_fixtures` |
| ws.target_status | WS target status | `fixtures/ws/target-status.success.json` | `fixtures/ws/unknown-type.rejection.json` | `snapshots/schema.ws-message.json` | `wire_fixtures` |
| sse.log.chunk | SSE `log.chunk` | `fixtures/sse/log.chunk.success.json` | `fixtures/sse/log.chunk.rejection.sequence-zero.json` | `snapshots/schema.sse-event.json` | `wire_fixtures` |
| sse.log.complete | SSE `log.complete` | `fixtures/sse/log.complete.success.json` | `fixtures/sse/resume.rejection.illegal-cursor.json` | `snapshots/schema.sse-event.json` | `wire_fixtures` |
| jwt.claims | JWT claims | `fixtures/jwt/claims.success.json` | `fixtures/jwt/expired.rejection.json` | `snapshots/schema.jwt-claims.json` | `rejection_cases` |
| jwt.server.http | server HTTP JWT claims | `fixtures/jwt/server-http.success.json` | `fixtures/jwt/server-scheduler-aud.rejection.json` | `snapshots/schema.jwt-claims.json` | `rejection_cases` |
| jwt.server.runner | server runner JWT claims | `fixtures/jwt/server-runner.success.json` | `fixtures/jwt/server-runner-scope.rejection.json` | `snapshots/schema.jwt-claims.json` | `rejection_cases` |
| object_key.log | `environment/{id}/build/{attempt}/log/{sequence}.json` | `fixtures/object-key/log.success.json` | `fixtures/object-key/traversal.rejection.json` | `snapshots/schema.object-key.json` | `rejection_cases` |
| object_key.log.manifest | `environment/{id}/build/{attempt}/log/manifest.json` | `fixtures/object-key/log.manifest.success.json` | `fixtures/object-key/log.manifest.traversal.rejection.json` | `snapshots/schema.log-manifest-object-key.json` | `rejection_cases` |
| log.manifest | compact log manifest JSON | `fixtures/log/manifest.success.json` | `fixtures/log/manifest.rejection.sequence-zero.json` | `snapshots/schema.log-manifest.json` | `rejection_cases` |
| sse.encode | SSE `id`/`event`/`data` frame | `fixtures/sse/log.chunk.success.json` | `fixtures/sse/log.chunk.rejection.sequence-zero.json` | `snapshots/schema.sse-event.json` | `wire_fixtures` |
| object_key.image | `environment/{environment_id}/image/{image_id}/sha256/{hex64}` | `fixtures/object-key/image.success.json` | `fixtures/object-key/image.traversal.rejection.json` | `snapshots/schema.image-object-key.json` | `rejection_cases` |

## HTTP routes

| Method | Path | Auth | Required headers | Success |
|---|---|---|---|---|
| GET | `/v1/health` | none | none | 200 JSON |
| POST | `/v1/tasks` | Bearer, scope `task.write` | `X-Request-Id`, `Idempotency-Key` | 200 JSON |
| GET | `/v1/tasks/{task_id}` | Bearer, scope `task.read` | `X-Request-Id` | 200 JSON |
| POST | `/v1/tasks/{task_id}/retry` | Bearer, scope `task.write` | `X-Request-Id` | 200 JSON |
| GET | `/v1/attempts/{attempt_id}/logs` | Bearer, scope `log.read` | `X-Request-Id` | 200 `text/event-stream` |
| GET | `/v1/attempts/{attempt_id}/targets` | Bearer, scope `task.read` | `X-Request-Id` | 200 JSON |
| GET | `/v1/workers` (WebSocket) | Bearer, scope `runner.connect` | `X-Request-Id` | 101 |

Every protected operation declares a 401 `ErrorEnvelope` response. A JWT or
scope failure uses `error.code` `invalid_jwt`. A missing or illegal
`X-Request-Id` is a 400 with `error.code` `invalid_request`. When the header is
legal, `error.request_id` echoes it.

## JWT policies

| Policy | `iss` | `aud` | Scopes | `max_ttl_secs` |
|---|---|---|---|---|
| `TEST_JWT_POLICY` | `https://orion.test/issuer` | `orion.v1.scheduler` | `runner.dispatch` | 900 |
| `SERVER_HTTP_JWT_POLICY` | `https://orion.test/issuer` | `orion.v1.server` | `task.write`, `task.read`, `log.read` | 900 |
| `SERVER_RUNNER_JWT_POLICY` | `https://orion.test/issuer` | `orion.v1.server` | `runner.connect` | 900 |

The server verifies HS256 only, then runs `JwtClaims::validate` with the
matching policy, then checks the route scope. Any other scope is a 401.

## HTTP DTOs

`HealthResponse` fields: `namespace`, `version`, `status`.

`TaskGetResponse` fields: `namespace`, `version`, `task_id`, `attempt_id`, `status`, `targets`, `created_at`, `updated_at`.

`RetryRequest` fields: `namespace`, `version`.

`RetryResponse` fields: `namespace`, `version`, `task_id`, `attempt_id`, `status`.

`TargetStatusListResponse` fields: `namespace`, `version`, `items`, `next_cursor`.

`TargetStatusItem` fields: `namespace`, `version`, `status_id`, `attempt_id`, `task_id`, `target_path`, `target_package`, `target_name`, `target_configuration`, `category`, `identifier`, `action`, `status`, `created_at`, `updated_at`.

Timestamps are RFC3339 strings. `orion-contracts` does not depend on `chrono`.

## WebSocket

`Task`, `Ack`, `Output`, `Complete`, and `TargetStatus` require `lease_id`.
`Register` and `Heartbeat` do not.

`TargetStatus` fields: `namespace`, `version`, `worker_id`, `task_id`,
`attempt_id`, `lease_id`, `target_path`, `target_package`, `target_name`,
`target_configuration`, `category`, `identifier`, `action`, `status`.

OpenAPI snapshot: `crates/orion-contracts/snapshots/openapi-orion-v1.json`.

JWT fixtures are claims JSON only. They use the test issuer `https://orion.test/issuer` and must not include signing keys. Service tokens are short-lived (`exp - nbf <= 900`).

SSE resume: the event `cursor` equals the decimal `sequence`. Clients resume with that cursor; `01`, empty, and non-digits are rejected.

Object keys reject `..`, absolute prefixes, extra segments, leading-zero sequences, environment-boundary mismatch, and image keys that are not `sha256/{hex64}`. Manifest keys use `.../log/manifest.json` and never embed a chunk-key list; `last_sequence` must be >= 1.

SSE frames from `encode_sse_event` are `id: {cursor}\\nevent: {type}\\ndata: {compact json}\\n\\n`. Error code `unavailable` is for storage timeout, exhausted retry, and hub lag.
