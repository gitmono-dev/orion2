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
| http.get.v1.ready | `GET /v1/ready` (loopback only) | `fixtures/http/ready.success.json` | `fixtures/http/ready.unavailable.json` | `snapshots/schema.http.ready-response.json` | `wire_fixtures` |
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
| ws.cancel | WS cancel | `fixtures/ws/cancel.success.json` | `fixtures/ws/cancel.rejection.missing-lease-id.json` | `snapshots/schema.ws-message.json` | `wire_fixtures` |
| sse.log.chunk | SSE `log.chunk` | `fixtures/sse/log.chunk.success.json` | `fixtures/sse/log.chunk.rejection.sequence-zero.json` | `snapshots/schema.sse-event.json` | `wire_fixtures` |
| sse.log.complete | SSE `log.complete` | `fixtures/sse/log.complete.success.json` | `fixtures/sse/resume.rejection.illegal-cursor.json` | `snapshots/schema.sse-event.json` | `wire_fixtures` |
| jwt.claims | JWT claims | `fixtures/jwt/claims.success.json` | `fixtures/jwt/expired.rejection.json` | `snapshots/schema.jwt-claims.json` | `rejection_cases` |
| jwt.server_http | server HTTP JWT claims | `fixtures/jwt/server-http.success.json` | `fixtures/jwt/scope.rejection.json` | `snapshots/schema.jwt-claims.json` | `wire_fixtures` |
| jwt.server_runner | server runner JWT claims | `fixtures/jwt/server-runner.success.json` | `fixtures/jwt/scope.rejection.json` | `snapshots/schema.jwt-claims.json` | `wire_fixtures` |
| object_key.log | `environment/{id}/build/{attempt}/log/{sequence}.json` | `fixtures/object-key/log.success.json` | `fixtures/object-key/traversal.rejection.json` | `snapshots/schema.object-key.json` | `rejection_cases` |
| object_key.log.manifest | `environment/{id}/build/{attempt}/log/manifest.json` | `fixtures/object-key/log.manifest.success.json` | `fixtures/object-key/log.manifest.traversal.rejection.json` | `snapshots/schema.log-manifest-object-key.json` | `rejection_cases` |
| log.manifest | compact log manifest JSON | `fixtures/log/manifest.success.json` | `fixtures/log/manifest.rejection.sequence-zero.json` | `snapshots/schema.log-manifest.json` | `rejection_cases` |
| sse.encode | SSE `id`/`event`/`data` frame | `fixtures/sse/log.chunk.success.json` | `fixtures/sse/log.chunk.rejection.sequence-zero.json` | `snapshots/schema.sse-event.json` | `wire_fixtures` |
| object_key.image | `environment/{environment_id}/image/{image_id}/sha256/{hex64}` | `fixtures/object-key/image.success.json` | `fixtures/object-key/image.traversal.rejection.json` | `snapshots/schema.image-object-key.json` | `rejection_cases` |

## HTTP contract

Business paths are `GET /v1/health`, `GET /v1/tasks`, `POST /v1/tasks`,
`GET /v1/tasks/{task_id}`, `POST /v1/tasks/{task_id}/retry`,
`POST /v1/tasks/{task_id}/cancel`,
`GET /v1/attempts/{attempt_id}/logs`, `GET /v1/attempts/{attempt_id}/targets`,
`GET /v1/workers` (WebSocket), `GET /v1/workers/status`,
`POST /v1/integrations/mega2/cl-webhooks`, and
`POST /v1/integrations/mega2/outbox/redrive`. Health is public. `POST /v1/integrations/mega2/cl-webhooks`
authenticates via canonical V2 HMAC-SHA256 headers (`X-Mega-Event`, `X-Mega-Event-Id`,
`X-Mega-Timestamp`, `X-Mega-Signature-V2`). The other business
operations declare a 401 response and require `X-Request-Id`; create also
requires `Idempotency-Key`. The logs success response is `text/event-stream`.

The server also provides `GET /v1/ready` only to loopback clients. It uses the
cached startup result, `SELECT 1`, and the readiness sentinel HeadObject probe.
It returns 200 with `status=ready`, or 503 with `status=unavailable`, without
dependency addresses, credentials, payloads, or log bodies. These probes do not
rerun migration or write business data or objects.

The production proxy exposes only the business paths above. `/v1/ready` and
every other path return 404 without reaching the server. Database, bucket, and
upstream listeners are not public proxy targets. The proxy listen address must
be an approved private address; there is no public bridge-port mapping.

`SERVER_HTTP_JWT_POLICY` and `SERVER_RUNNER_JWT_POLICY` use issuer
`https://orion.test/issuer`, audience `orion.v1.server`, HS256, and a 900-second
maximum TTL. HTTP scopes are `task.write`, `task.read`, and `log.read`; the
runner scope is `runner.connect`. `TEST_JWT_POLICY` remains audience
`orion.v1.scheduler` with scope `runner.dispatch`.

## HTTP DTOs

`HealthResponse` fields: `namespace`, `version`, `status`.

`ReadyResponse` fields: `namespace`, `version`, `status`; `status` is `ready`
or `unavailable` and is used for the loopback 200 and 503 responses.

`TaskGetResponse` fields: `namespace`, `version`, `task_id`, `attempt_id`, `status`, `targets`, `source` (optional `TaskSourceRef`, omitted when absent), `created_at`, `updated_at`.

`TaskListResponse` (`GET /v1/tasks`, scope `task.read`, `#[serde(deny_unknown_fields)]`) fields: `namespace`, `version`, `items` (`Vec<TaskSummaryItem>`), `next_cursor` (optional RFC3339-nanos + `|` + `task_id` keyset cursor ordered by `created_at DESC, task_id DESC`). Supported query filters (unknown query parameters return `400 invalid_request`): `cl_link`, `commit_sha`, `repo_path`, `status` (`pending|leased|running|succeeded|failed|cancelled`), `attempt_id` (matches any historical or latest attempt in the caller's environment), `limit` (`1..=100`, default `50`), `cursor`.

`TaskSummaryItem` fields: `namespace`, `version`, `task_id`, `attempt_id` (latest attempt), `matched_attempt_id` (optional, populated when filtered by `attempt_id`, omitted when `None`), `status`, `targets`, `source` (optional `TaskSourceRef`, omitted when `None`), `created_at`, `updated_at`.

`TaskSourceRef` fields (`#[serde(deny_unknown_fields)]`, optional on `TaskCreateRequest`, `TaskGetResponse`, `TaskSummaryItem`, and `WsMessage::Task` with `#[serde(default, skip_serializing_if = "Option::is_none")]`):
- `repo_path`: JSON Schema enforces `minLength=1`, `maxLength=512`, `pattern=^/[A-Za-z0-9._/-]{0,511}$`; runtime `validate()` additionally rejects `..` traversal (as well as `\`, `\0`, whitespace, `@`, `?`, `#`).
- `commit_sha`: JSON Schema & runtime enforce `pattern=^([0-9a-f]{40}|[0-9a-f]{64})$` (40-char SHA-1 or 64-char SHA-256 lowercase hex).
- `cl_link` (optional): JSON Schema enforces `minLength=1`, `maxLength=128`, `pattern=^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$`; runtime `validate_id` additionally rejects `..`.
- `ref_name` (optional): JSON Schema enforces `minLength=1`, `maxLength=256`, `pattern=^[^-\s\\][^\s\\]{0,255}$`; runtime `validate()` additionally enforces UTF-8 byte length `<= 256` (JSON Schema `maxLength` counts Unicode code points), rejects `..` traversal, rejects `\u{FEFF}` (matching ECMAScript `\s`), and rejects all control characters.
- `head_revision` (optional `i64`, omitted when `None`): JSON Schema enforces `minimum=1`. Strict request validation (`TaskCreateRequest::validate`) requires `head_revision >= Some(1)` whenever `cl_link.is_some()`, and forbids `head_revision.is_some()` whenever `cl_link.is_none()` (`400 invalid_request`). Read/dispatch validation (`TaskSourceRef::validate_read`, used on `GET /v1/tasks`, `GET /v1/tasks/{task_id}`, and `WsMessage::Task`) preserves forward-upgrade compatibility for historical pre-0004 CL rows whose `head_revision` is `None`.

`POST /v1/tasks` validates and persists `source`, `GET /v1/tasks/{task_id}` and `GET /v1/tasks` return it, and WS `WsMessage::Task` dispatches it to workers (omitting `"source"` and `"head_revision"` whenever `None`). Submitting a duplicate `Idempotency-Key` with a different `source` returns `409 conflict`. For CL tasks (`source.cl_link.is_some()`), `POST /v1/tasks` atomically locks `cl_head_watermarks`: initializes the watermark when absent, rejects stale `head_revision < accepted_head_revision` with `409 stale_head_revision` (zero task created, zero active tasks cancelled), rejects same-revision `commit_sha` mismatch with `409 conflict`, advances higher `head_revision` while atomically cancelling superseded active tasks (pushing post-commit WS `Cancel`), and enqueues `ci_callback_outbox(status = "pending")`.

`#[serde(deny_unknown_fields)]` lockstep compatibility matrix:
- When `source` is `None`, the `"source"` key is omitted on serialization, preserving 100% wire compatibility with clients and fixtures that do not send `source`.
- Within the `orion2` workspace, `orion-server` and all worker implementations share `orion-contracts` and upgrade in lockstep; any unupgraded WS peer encountering a frame containing `"source"` fails decoding cleanly and closes its connection without crashing.

`RetryRequest` fields: `namespace`, `version`.

`RetryResponse` (`POST /v1/tasks/{task_id}/retry`, scope `task.write`) fields: `namespace`, `version`, `task_id`, `attempt_id`, `status`.
- Optional `Idempotency-Key` header: when omitted, behavior is unchanged (non-CL and current-head CL retries create a new attempt only when task and latest attempt are `failed`). When present, the header must be a single valid Orion ID (`validate_id`, otherwise `400 invalid_request`; duplicate headers also return `400 invalid_request`). Repeating a retry for the same `task_id` with the same `Idempotency-Key` (while non-CL or at the current CL watermark) returns `200` with the original `attempt_id`, does not trigger worker re-dispatch, and creates zero additional `build_attempts`, `ci_callback_outbox`, `lifecycle_events`, or `audit_events` rows.
- CL watermark guard (evaluated before idempotency replay and status checks): for tasks with `source.cl_link`, the server locks `cl_head_watermarks FOR UPDATE` before `tasks` in global row-lock order; retrying a task whose `cl_head_revision` is behind `accepted_head_revision` (including cancelled superseded tasks, same-revision `commit_sha` mismatch, legacy pre-0004 CL rows without `cl_head_revision`, or replaying an older `Idempotency-Key` after the CL head has advanced) fails closed with `409 stale_head_revision` and creates zero new attempts, outbox, lifecycle, or audit rows.

`TaskCancelResponse` (`POST /v1/tasks/{task_id}/cancel`, `#[serde(deny_unknown_fields)]`) fields: `namespace`, `version`, `task_id`, `attempt_id` (optional, omitted when `None`), `status` (`"cancelled"`). Error codes: `400 invalid_request` (invalid `task_id` or missing/invalid `X-Request-Id`), `401 invalid_jwt` (missing/invalid JWT or missing `task.write` scope), `404 not_found` (task missing or in another environment), `409 conflict` (task is already in a terminal state).

`TargetStatusListResponse` fields: `namespace`, `version`, `items`, `next_cursor`.

`TargetStatusItem` fields: `namespace`, `version`, `status_id`, `attempt_id`, `task_id`, `target_path`, `target_package`, `target_name`, `target_configuration`, `category`, `identifier`, `action`, `status`, `created_at`, `updated_at`.

`WorkerSessionListResponse` (`GET /v1/workers/status`, scope `task.read`, `#[serde(deny_unknown_fields)]`) fields: `namespace`, `version`, `items` (`Vec<WorkerSessionItem>`), `next_cursor` (optional `worker_id` keyset cursor ordered by `worker_id ASC`). Supported query parameters (unknown or duplicate parameters return `400 invalid_request`): `status` (`connected|disconnected|revoked`), `limit` (`1..=100`, default `50`), `cursor`.

`WorkerSessionItem` fields: `namespace`, `version`, `session_id`, `worker_id`, `hostname`, `status`, `connected` (boolean true only when DB status is `connected` and the worker holds an active WebSocket connection in the live `WorkerRegistry`), `last_seen_at`, `connected_at`.

`POST /v1/integrations/mega2/cl-webhooks` (canonical V2 HMAC-SHA256 signed Mega2 CL ingress, body `<= 65536` bytes):
- Returns `503 unavailable` when `ORION_MEGA2_CL_WEBHOOK_SECRET`/`_FILE` is not configured.
- Requires single valid `X-Mega-Timestamp` (ASCII Unix seconds within `±ORION_MEGA2_WEBHOOK_MAX_SKEW_SECS`, default `300`), `X-Mega-Event-Id` (`validate_id`), `X-Mega-Event`, and `X-Mega-Signature-V2` (`sha256=<64-lowercase-hex>` over `"orion-mega-v2\nPOST\n/v1/integrations/mega2/cl-webhooks\n{ts}\n{event_id}\n{event}\n{body_sha256}"` verified in constant time); any failure returns `401 invalid_signature`.
- Only `cl.created`/`cl.updated` with `cl.status == "open"` and `cl.head_revision >= 1` create tasks (others return `200 { "action": "ignored" }`, still rejecting `event_id` replay conflicts with `409 conflict`).
- Actionable events bind `cl_head_revision`, `ref_name = "refs/cl/<link>"`, and configured `ORION_MEGA2_DEFAULT_TARGETS` (default `["//:"]`, validated at startup against `validate_target`).
- Persistent replay & durable business deduplication: same `event_id` + same `(event, body_sha256)` returns `200 { "action": "deduplicated", "task_id", "attempt_id", ... }`; same `event_id` + different content returns `409 conflict`; after replay retention expiry (`ORION_MEGA2_WEBHOOK_REPLAY_RETENTION_SECS >= 604800`), redelivered same revision returns `200 { "action": "deduplicated" }` via permanent `tasks(environment_id, 'mega2-webhook', 'mega2-cl:{link}:rev:{rev}')` and stale revision returns `200 { "action": "ignored_stale_revision" }` with zero duplicate tasks.
- Higher `head_revision` advances `cl_head_watermarks`, atomically cancels superseded active tasks (pushing post-commit WS `Cancel`), creates the new task, enqueues `ci_callback_outbox(status = "pending")`, and dispatches workers.

`POST /v1/integrations/mega2/outbox/redrive` (scope `task.write`, requires `X-Request-Id`):
- Optional JSON body (`#[serde(deny_unknown_fields)]`): `{ "limit": 1..=100 }` (empty body or `{}` defaults to `50`). `limit == 0`, `limit > 100`, unknown fields, or malformed JSON return `400 invalid_request`. Missing/invalid JWT or wrong scope returns `401 invalid_jwt`.
- Bounded by `ORION_MEGA2_OUTBOX_MAX_REDRIVE_AGE_SECS` (`3600..=604800`, default `604800`, validated at startup): re-queues eligible `dead_letter` rows belonging strictly to `claims.environment_id` (`created_at >= now - max_age`) back to `pending` (`attempt_count = 0`, `next_retry_at = now`, preserving immutable `nonce` and frozen `payload_json`) and wakes the `ci_callback_outbox` dispatcher via `Notify` to redeliver with a fresh `X-Orion-Timestamp` and recomputed canonical V2 signature.
- Expired `dead_letter` rows (`created_at < now - max_age`) are skipped and counted in `skipped_expired_count`. Response (`200 OK`): `{ "redriven_count": u64, "skipped_expired_count": u64 }`.

Timestamps are RFC3339 strings. `orion-contracts` does not depend on `chrono`.

## WebSocket

`Task`, `Ack`, `Output`, `Complete`, `TargetStatus`, and `Cancel` require `lease_id`.
`Register` and `Heartbeat` do not.

`Cancel` (`type = "cancel"`, server-to-worker) fields: `namespace`, `version`, `worker_id`, `task_id`, `attempt_id`, `lease_id`. All four IDs pass `validate_id`. After a task is cancelled in `orion-db`, any subsequent worker `Output`, `TargetStatus`, or `Complete` frame carrying the revoked `lease_id` is rejected with plaintext `stale_lease`.

`TargetStatus` fields: `namespace`, `version`, `worker_id`, `task_id`,
`attempt_id`, `lease_id`, `target_path`, `target_package`, `target_name`,
`target_configuration`, `category`, `identifier`, `action`, `status`.

The first frame must be a valid register within 5 seconds. Only one connected
session is allowed per worker and environment; duplicate sessions are rejected.
The server-generated register audit request ID is distinct from the session ID,
and `credential_id` equals `worker_id`.

OpenAPI snapshot: `crates/orion-contracts/snapshots/openapi-orion-v1.json`.

JWT fixtures are claims JSON only. They use the test issuer `https://orion.test/issuer` and must not include signing keys. Service tokens are short-lived (`exp - nbf <= 900`).

SSE resume: the event `cursor` equals the decimal `sequence`. Clients resume with `after=<cursor>` or the same `Last-Event-ID`; when both are present they must match or the response is 400. `01`, empty, and non-digits are rejected. History is read in pages of at most 50 events, live events are deduplicated by event type and sequence, and `log.complete` is emitted once even when it shares the last chunk's sequence. A resume cursor suppresses replayed chunks, not the distinct completion event. Hub lag emits an `unavailable` error frame and ends the stream for a subsequent resume.

Object keys reject `..`, absolute prefixes, extra segments, leading-zero sequences, environment-boundary mismatch, and image keys that are not `sha256/{hex64}`. Manifest keys use `.../log/manifest.json` and never embed a chunk-key list; `last_sequence` must be >= 1.

SSE frames from `encode_sse_event` are `id: {cursor}\\nevent: {type}\\ndata: {compact json}\\n\\n`. Error code `unavailable` is for storage timeout, exhausted retry, and hub lag.
