# End-to-End ChangeList (CL) Build Pipeline Operations Guide

This guide documents the cross-repository ChangeList (CL) build pipeline spanning
`mega2`, `orion2` (`orion-server`, `orion-worker`, `buck2-agent`, RustFS), and
`megaui`, covering architecture boundaries, configuration and secrets, canonical
V2 webhook/callback signing, enforced Cedar authorization, monotonic
`head_revision` state transitions, durable outbox redrive, and the isolated
15-container E2E verification runbook.

> **Scope & Related Docs:** This guide covers the delivered CL Checks/Builds BFF
> and UI subset of `PT-09` and the local three-repository real Buck2 CL E2E
> subset of `PT-10` implemented by
> [plan-20261124-cl-build-pipeline.md](../plan/plan-20261124-cl-build-pipeline.md).
> For control-plane details see [server.md](server.md) and
> [orion-v1.md](../api/orion-v1.md); for containerized worker and `scorpiofs` /
> `libra` workspace details see [worker.md](worker.md); for roadmap status see
> [plan-long.md](../plan/plan-long.md) and [plan-status.md](../plan/plan-status.md).

## Three-Repository Architecture & Isolation Boundaries

1. **`mega2` (Monorepo, CL Source of Truth, Cedar Policy, Merge Gate):**
   - Owns its own PostgreSQL database, Redis, and object storage.
   - In `push_policy = "review"` mode, pushes to `refs/heads/*` create or update
     a ChangeList, atomically persist `refs/cl/<link>`, increment
     `mega_cl.head_revision`, invalidate stale `CiStatus` rows in place, and
     enqueue a durable `cl_webhook_outbox` record in the same transaction.
   - Exposes `PUT /api/v1/cl/{link}/checks/ci` (canonical V2 HMAC) to record
     monotonic CI statuses and `GET /api/v1/cl/{link}/ci-authz?action=read|write`
     to evaluate enforced Cedar repository/CL permissions (`viewRepo` vs
     `editMergeRequest`).
   - Enforces the B3 merge gate (`ensure_ci_check_passed` + `push_queue_service`
     `FOR UPDATE` check with zero network I/O inside the lock) when
     `[ci_checks].enabled = true`.
   - Never restores legacy `[build]` / `[orion_server]` / `orion_tasks` tables
     or config sections.

2. **`orion2` (Build Control Plane & Executor):**
   - Owns its own independent PostgreSQL database and RustFS object storage; it
     never reads or writes `mega2` or `megaui` databases.
   - Accepts `POST /v1/integrations/mega2/cl-webhooks` (canonical V2 HMAC) and
     manual `POST /v1/tasks` / `POST /v1/tasks/{task_id}/retry` /
     `POST /v1/tasks/{task_id}/cancel` (short-lived HS256 Service JWT).
   - Serializes every CL build trigger against `cl_head_watermarks FOR UPDATE`
     using the global lock order
     `environments < cl_head_watermarks < worker_sessions < tasks < build_attempts < dispatch_leases < build_log_cursors`.
   - Dispatches builds to `orion-worker` (`ORION_WORKER_WORKSPACE_BACKEND=libra`)
     which fetches unmerged `refs/cl/<link>` (`+<ref>:refs/remotes/origin/<suffix>`
     with full-history fallback and detached checkout at exact `commit_sha`) and
     executes real `buck2 build` via resident `buck2-agent`.
   - Streams build output chunks to RustFS + SSE (`GET /v1/attempts/{id}/logs`)
     and delivers monotonic CI callbacks to `mega2` via the `lease_epoch`-fenced
     `ci_callback_outbox` dispatcher.

3. **`megaui` (Browser Entrypoint, CSRF, BFF & Live SSE Proxy):**
   - Owns its own application database; in `MEGA_CODE_DATA_BACKEND=mega2` mode
     persists only immutable `(link <-> number)` mappings in `mega_cl_links`
     and projects mutable CL state live from `mega2` without writeback races.
   - Protects every cookie-authenticated `/api/mega/` mutation with canonical
     origin CSRF (`requireSameOriginCsrf`), authorizes every CL-, task-, and
     attempt-scoped Orion2 BFF request via `mega2` `GET /api/v1/cl/{link}/ci-authz`
     (while workspace-scoped `GET /api/mega/orion/workers/status` enforces active
     non-banned workspace membership via `assertWorkspaceMember` pinned to
     server-bound `ORION2_ENVIRONMENT_ID`), mints 60-second HS256 Service JWTs
     server-side (never exposed to browsers), and streams build logs via a
     backpressure-decoupled SSE proxy with bounded revocation enforcement.

```mermaid
flowchart LR
    Dev["Developer / Browser"] -->|libra push| Mega["mega2 (CL / Cedar / Outbox / B3)"]
    Dev -->|HTTPS + Session Cookie + Origin| UI["megaui (CSRF + Authz BFF + SSE)"]
    Mega -->|V2 HMAC cl_webhook_outbox| Orion["orion-server (Watermark + Outbox + RustFS)"]
    Orion -->|WS Task / Cancel| Worker["orion-worker (libra) -> buck2-agent"]
    Worker -->|WS output / target / complete| Orion
    Orion -->|V2 HMAC ci_callback_outbox| Mega
    UI -->|GET /ci-authz + CL API| Mega
    UI -->|60s HS256 Service JWT + SSE| Orion
```

## Configuration & Secret Management

All secrets must be injected at runtime via mounted secret files (`/run/secrets/*`,
mode `0600`) or secret-manager environment variables. Never commit plaintext
secrets or host-specific paths into version control.

### `orion2` (`orion-server` & `orion-worker`)

| Variable | Default / Bounds | Purpose |
|---|---|---|
| `ORION_MEGA2_CL_WEBHOOK_SECRET_FILE` | Optional; file-only (`>= 32` bytes; inline `ORION_MEGA2_CL_WEBHOOK_SECRET` rejected at startup) | Shared HMAC secret file for inbound `POST /v1/integrations/mega2/cl-webhooks`; unset fails closed with `503` |
| `ORION_MEGA2_DEFAULT_ENV_ID` | `default` (valid Orion ID) | Target Orion environment ID for webhook-created CL tasks |
| `ORION_MEGA2_DEFAULT_TARGETS` | `//:` | Comma-separated Buck2 targets validated via `validate_target` at startup |
| `ORION_MEGA2_WEBHOOK_MAX_SKEW_SECS` | `300` | Allowed `X-Mega-Timestamp` clock skew window (`±secs`) |
| `ORION_MEGA2_WEBHOOK_REPLAY_RETENTION_SECS` | `604800` (`>= 604800` enforced) | Minimum 7-day retention for `webhook_replay_events` |
| `ORION_MEGA2_CALLBACK_BASE_URL` | Optional; pathless `http(s)://host[:port]` | `mega2` origin for `ci_callback_outbox`; non-loopback HTTP requires `ORION_ALLOW_CONTAINER_BRIDGE=1` |
| `ORION_MEGA2_CALLBACK_SECRET_FILE` | Required with callback URL; file-only (`>= 32` bytes; inline `ORION_MEGA2_CALLBACK_SECRET` rejected at startup) | Shared HMAC secret file for outbound `PUT /api/v1/cl/{link}/checks/ci` |
| `ORION_MEGA2_DETAILS_URL_BASE` | Optional `http(s)` base URL | Optional base URL used when freezing `details_url` in callback payloads |
| `ORION_MEGA2_CALLBACK_TIMEOUT_SECS` | `10` (`2..=15`) | Per-attempt HTTP timeout for outbound CI callbacks |
| `ORION_MEGA2_OUTBOX_LEASE_SECS` | `45` (`>= timeout + 30`, max `3600`) | Lease duration for `ci_callback_outbox` claims |
| `ORION_MEGA2_OUTBOX_MAX_IN_FLIGHT` | `8` (`1..=16`) | Bounded concurrent `JoinSet` batch size for `ci_callback_outbox` |
| `ORION_MEGA2_OUTBOX_MAX_REDRIVE_AGE_SECS` | `604800` (`3600..=604800`) | Hard upper bound (max 7 days) on dead-letter redrive age |
| `ORION_WORKER_WORKSPACE_BACKEND` | `scorpiofs` (`libra` for unmerged CLs) | Set to `libra` with `ORION_WORKER_MEGA2_BASE_URL`, `ORION_WORKER_MEGA2_USERNAME`, and `ORION_WORKER_MEGA2_TOKEN_FILE` |

### `mega2`

| Config Key / Env Override | Default / Bounds | Purpose |
|---|---|---|
| `[monorepo].push_policy` (`MEGA_MONOREPO__PUSH_POLICY`) | `trunk` (`review` for CLs) | Enables CL creation/updates and `refs/cl/<link>` advertisement |
| `[cedar].enforcement` (`MEGA_CEDAR__ENFORCEMENT`) | `off` (`enforce` required for CI) | Must be `enforce` for `GET /api/v1/cl/{link}/ci-authz` to grant access |
| `[ci_checks].enabled` (`MEGA_CI_CHECKS__ENABLED`) | `false` | Gates `PUT /checks/ci`, Merge Box `CiStatus`, and B3 merge enforcement |
| `[ci_checks].hmac_secret` (`MEGA_CI_CHECKS__HMAC_SECRET`) | `None`; `>= 32` bytes when enabled | Matches `orion2` `ORION_MEGA2_CALLBACK_SECRET`; redacted via `SecretString` |
| `[ci_checks].max_skew_secs` | `300` | Allowed `X-Orion-Timestamp` skew (`±secs`) |
| `[ci_checks].nonce_retention_secs` | `604800` (`>= 604800` enforced) | Minimum 7-day retention for `ci_callback_nonces` |
| `MEGA_WEBHOOK_SECRET_ENC_KEY` | Required for webhook secrets | Encryption key protecting stored webhook signing secrets |
| `[webhook_delivery].allow_http` (`MEGA_WEBHOOK_DELIVERY__ALLOW_HTTP`) | `false` | Opt-in for plaintext HTTP webhook targets (isolated test networks only) |
| `[webhook_delivery].allow_loopback` (`MEGA_WEBHOOK_DELIVERY__ALLOW_LOOPBACK`) | `false` | Opt-in for loopback webhook targets |
| `[webhook_delivery].allowed_private_cidrs` (`MEGA_WEBHOOK_DELIVERY__ALLOWED_PRIVATE_CIDRS`) | `[]` | Comma-separated private CIDR allowlist; rejects `0.0.0.0/0`, `::/0`, `169.254.0.0/16`, `::ffff:169.254.0.0/112` |
| `[webhook_delivery].total_deadline_secs` | `60` (`5..=60`) | Total delivery attempt budget per claim |
| `[webhook_delivery].outbox_lease_secs` | `90` (`>= total_deadline_secs + 30`, max `86400`) | Lease duration for `cl_webhook_outbox` claims |
| `[webhook_delivery].max_in_flight` | `4` (`1..=16`) | Bounded concurrent worker pool size for `cl_webhook_outbox` |
| `[webhook_delivery].max_redrive_age_secs` | `604800` (`3600..=604800`) | Hard upper bound (max 7 days) on dead-letter webhook redrive age |

### `megaui`

| Variable | Default / Bounds | Purpose |
|---|---|---|
| `MEGA_CODE_DATA_BACKEND` | `local` (`mega2` for live CLs) | Selects live writeback-free `mega2` CL projection |
| `MEGA2_API_BASE_URL` | Required with `mega2` backend | Internal base URL for `mega2` REST and `/ci-authz` calls |
| `APP_BASE_URL`, `BETTER_AUTH_URL`, `BETTER_AUTH_TRUSTED_ORIGINS` | Canonical origin list | Sole allowlist for `requireSameOriginCsrf`; `Host` and `X-Forwarded-Host` are never trusted |
| `ORION2_BASE_URL` | Optional; pathless `http(s)` origin | Enables Orion2 BFF routes when set; unset returns `503 ORION2_UNCONFIGURED` |
| `ORION2_JWT_HMAC_SECRET` / `_FILE` | Required with `ORION2_BASE_URL`; `>= 32` bytes | Shared HS256 secret matching `orion-server` |
| `ORION2_JWT_ISSUER` / `_AUDIENCE` / `_KEY_ID` / `_SUBJECT` | Defaults match `orion-server` (`sub=service-megaui`) | Claims stamped onto 60s single-scope JWTs (`task.read`, `task.write`, `log.read`) |
| `ORION2_ENVIRONMENT_ID` | `default` | Server-bound Orion environment ID (client-supplied `environment_id` is rejected on `/api/mega/orion/tasks` and ignored on `/api/mega/orion/workers/status`) |
| `ORION2_DEFAULT_TARGETS` | `//:` | Comma-separated default Buck2 targets for manual trigger |
| `ORION2_TIMEOUT_MS` | `15000` (`500..=120000`) | Upstream Orion2 HTTP request + body read timeout |
| `ORION2_SSE_RECHECK_INTERVAL_MS` | `15000` (`1000..=15000`) | Periodic auth recheck cadence while streaming SSE |
| `ORION2_SSE_RECHECK_TIMEOUT_MS` | `2000` (`200..=2000`) | Timeout per session + Cedar recheck probe |
| `ORION2_SSE_TEARDOWN_TIMEOUT_MS` | `1000` (`100..=1000`) | Bounded teardown budget after denial/timeout |
| `ORION2_SSE_MAX_DURATION_MS` | `600000` (`10000..=600000`) | Maximum SSE connection lifetime before graceful `retry: 1000` close |

## Canonical V2 HMAC Signatures & 7-Day Replay Boundary

Both cross-service channels sign the exact same canonical V2 envelope using
`HMAC-SHA256(secret, canonical_input)` formatted as `sha256=<lowercase_hex>` and
compared in constant time:

```text
orion-mega-v2
<HTTP_METHOD_UPPER>
<NORMALIZED_PATH>
<TIMESTAMP_ASCII>
<EVENT_ID_OR_NONCE>
<EVENT_TYPE_OR_EMPTY>
<LOWERCASE_SHA256_HEX(raw_http_body_bytes)>
```

- **`mega2 -> orion2` (`POST /v1/integrations/mega2/cl-webhooks`):**
  - Headers: `X-Mega-Event`, `X-Mega-Event-Id`, `X-Mega-Timestamp`,
    `X-Mega-Signature-V2` (plus legacy `X-Mega-Signature`).
  - Replay protection: `webhook_replay_events(environment_id, event_id)` checks
    `(event_type, body_sha256)` before JSON parsing (same payload -> idempotent
    replay; different payload -> `409 conflict`).
  - Beyond replay retention: permanent business idempotency key
    `(environment_id, 'mega2-webhook', 'mega2-cl:{link}:rev:{rev}')` plus
    `cl_head_watermarks` ensures an ack-lost redelivery returns `200 deduplicated`
    or `200 ignored_stale_revision` with zero duplicate tasks.
- **`orion2 -> mega2` (`PUT /api/v1/cl/{link}/checks/ci`):**
  - Headers: `X-Orion-Timestamp`, `X-Orion-Nonce`, `X-Orion-Signature-V2` (with
    empty `EVENT_TYPE_OR_EMPTY` line and path `/api/v1/cl/{link}/checks/ci`).
  - Replay protection: `ci_callback_nonces(nonce)` serialized under
    `pg_advisory_xact_lock` checks `(cl_link, body_sha256)` before JSON parsing
    (mismatch -> `409 nonce_conflict`).
  - Beyond replay retention: if head has not moved, the monotonic state machine
    returns `200` idempotently; if head advanced or CL closed, `mega2` returns
    permanent `409 stale_head_revision` / `409 cl_not_open`, which `orion2`'s
    dispatcher treats as terminal confirmation.
- **Shared 7-Day Contract & Fresh Re-Signing:**
  - Every delivery retry and dead-letter redrive preserves the frozen JSON body
    bytes and immutable `event_id`/`nonce`, while minting a **fresh Unix
    timestamp** and recomputing the V2 signature so outages longer than `300s`
    recover cleanly.
  - Startup checks enforce `receiver.replay_retention >= 604800s >= sender.max_redrive_age`
    on both directions so redriven rows never outlive the receiver's replay window.

## Enforced Cedar Authorization & BFF Security Model

- **`mega2` `GET /api/v1/cl/{link}/ci-authz?action=read|write`:**
  - Requires authenticated `LoginUser` (`401`) and valid `action` (`400`).
  - Fails closed with `403 ci_authz_policy_not_enforced` whenever
    `[cedar].enforcement != "enforce"` (both `off` and `shadow` are denied).
  - Fails closed with `503 ci_authz_unavailable` if the Cedar entity store
    snapshot is missing or unreadable.
  - Evaluates Cedar `viewRepo` for `action=read` and `editMergeRequest` for
    `action=write`; all responses include `Cache-Control: no-store`.
- **`megaui` BFF Enforcement:**
  - Every cookie-authenticated write (`POST`/`PUT`/`DELETE` under `/api/mega/`)
    first passes `requireSameOriginCsrf(request)` (`403 CSRF_ORIGIN_REJECTED`).
  - For CL-, task-, and attempt-scoped Orion2 BFF endpoints (`checks`, `trigger`,
    `tasks`, `tasks/{taskId}`, `retry`, `cancel`, `targets`, `logs`),
    `orion-authz.ts` verifies active non-banned workspace membership
    (`assertWorkspaceMember`), binds the caller's exact case-sensitive `mega2`
    principal (rejecting ambiguous/conflicting principals with
    `403 ci_authz_principal_conflict`), and calls `mega2` `/ci-authz` with the
    caller's cookie.
  - For workspace-scoped `GET /api/mega/orion/workers/status`, the BFF verifies
    session authentication and active non-banned workspace membership
    (`assertWorkspaceMember` + `!banned`) before minting a 60s `task.read` JWT
    pinned to server-bound `ORION2_ENVIRONMENT_ID` (ignoring any client-supplied
    `environment_id`).
  - Task and attempt endpoints resolve ownership via `GET /v1/tasks/{taskId}` or
    `GET /v1/tasks?attempt_id={attemptId}` scoped to `ORION2_ENVIRONMENT_ID`
    before calling `/ci-authz`; missing CLs and Cedar denials both normalize to
    an identical `403 ci_authz_denied` response to avoid existence side channels.
  - SSE streams (`GET /api/mega/orion/attempts/{attemptId}/logs`) run a
    backpressure-decoupled timer that re-verifies both authoritative PostgreSQL
    session state (`resolveWebActor` with `disableCookieCache: true`) and `mega2`
    `ci-authz(read)`, tearing down both upstream and downstream streams within
    at most `15s + 2s + 1s = 18s` even when a slow client stalls reads.

## Monotonic `head_revision` State Machine & B3 Merge Gate

1. **CL Creation & Head Advancement (`mega2`):**
   - A newly created CL starts at `head_revision = 1` (independent of TP-07
     `mega_cl.revision`), writes `refs/cl/<link>` atomically in the same DB
     transaction, and inserts a `cl.created` `cl_webhook_outbox` row.
   - Each subsequent push or `update-branch` that moves `to_hash` increments
     `head_revision += 1`, updates `refs/cl/<link>`, transitions any existing
     `CiStatus` row in place to `INVALIDATED` (clearing `ci_task_id`,
     `ci_attempt_id`, `details_url` while keeping `ci_generation`), and inserts
     `cl.updated` into `cl_webhook_outbox` in one transaction.
2. **Watermark Serialization (`orion2`):**
   - `POST /v1/integrations/mega2/cl-webhooks`, `POST /v1/tasks`, and
     `POST /v1/tasks/{task_id}/retry` all lock `cl_head_watermarks FOR UPDATE`:
     - `rev < accepted_head_revision` -> webhook returns `200 ignored_stale_revision`;
       manual submit and retry return `409 stale_head_revision` with zero new
       tasks or attempts.
     - `rev == accepted_head_revision` with mismatched `commit_sha` -> `409 conflict`.
     - `rev > accepted_head_revision` -> advances watermark, atomically cancels
       all active tasks for older revisions, creates the new task bound to
       `(cl_link, refs/cl/<link>, head_revision)`, and pushes WS `Cancel` +
       `Task` after commit.
3. **Callback Lattice & Merge Gate (`mega2`):**
   - `PUT /api/v1/cl/{link}/checks/ci` locks `mega_cl -> check_result`, rejects
     non-open CLs (`409 cl_not_open`), stale revisions (`409 stale_head_revision`),
     and commit mismatches (`409 stale_commit`).
   - Within the current `head_revision`, higher `ci_generation` supersedes lower
     generations (`stale_generation` returns `200 { applied: false }`); within
     the same `ci_generation`, status rank is strictly monotonic:
     `PENDING (0) < RUNNING (1) < TERMINAL (2: PASSED | FAILED | CANCELLED)`.
     Regressions return `200 { applied: false, reason: "stale_status_transition" }`;
     conflicting terminal transitions return `409 already_terminal`.
   - When `[ci_checks].enabled = true`, Merge Box synthesizes `CiStatus = PENDING`
     (`UNMERGEABLE`) if no current-revision row exists, and requires `PASSED` on
     exact `(head_revision, to_hash)` for `MERGEABLE`.
   - Merge execution checks `ensure_ci_check_passed` at entry and re-verifies
     `expected_head_revision == cl.head_revision && cl.to_hash == row.new_id`
     and `CiStatus == PASSED` inside `push_queue_service`'s `mega_cl FOR UPDATE`
     lock with zero network I/O; CI gate rejections surface as HTTP `409 Conflict`
     at the `mega2` API boundary (and `409 MEGA_CONFLICT` in `megaui`).

## Durable Outbox & Dead-Letter Redrive Operations

Both `orion2` (`ci_callback_outbox`) and `mega2` (`cl_webhook_outbox`) claim
bounded batches (`<= max_in_flight`), increment `lease_epoch` atomically, and
fence every `mark_delivered`, `reschedule`, and `mark_dead_letter` write on
`(id, lease_owner, lease_epoch, lease_expires_at > now())` so stale holders affect
0 rows and never clobber a re-claimed row.

### Recovering `orion2` Dead-Letter CI Callbacks

When `mega2` experiences an outage longer than the retry backoff budget (20
attempts, moving rows to `dead_letter`), recover rows within the 7-day window
using a short-lived `task.write` Service JWT scoped to the target environment:

```bash
curl -fsS -X POST "http://127.0.0.1:18080/v1/integrations/mega2/outbox/redrive" \
  -H "Authorization: Bearer ${ORION_TASK_WRITE_JWT}" \
  -H "X-Request-Id: req-redrive-$(date -u +%Y%m%dt%H%M%Sz)" \
  -H "Content-Type: application/json" \
  -d '{"limit": 50}'
```

- Returns `200` with `{"redriven_count": <n>, "skipped_expired_count": <m>}`.
- `limit` must be in `1..=100`; rows older than
  `ORION_MEGA2_OUTBOX_MAX_REDRIVE_AGE_SECS` (default `604800s`) are skipped and
  counted in `skipped_expired_count`.
- Redriven rows keep their frozen `payload_json` and `nonce`, immediately wake
  the dispatcher, and are re-signed with a fresh `X-Orion-Timestamp`.

### Recovering `mega2` Dead-Letter CL Webhooks

- In `mega2`, `WebhookService::redrive_dead_letter_cl_webhooks(limit, now)`
  reschedules up to `100` `dead_letter` rows whose age does not exceed
  `[webhook_delivery].max_redrive_age_secs` (max `604800s`), resets
  `attempt_count = 0`, wakes the background outbox worker, and re-signs each
  frozen payload with a fresh `X-Mega-Timestamp` and immutable `X-Mega-Event-Id`.
- If a CL's `head_revision` has already moved past a dead-lettered event or the
  row exceeded 7 days, trigger a fresh build for the current `head_revision` from
  `megaui` Checks (`POST /api/mega/cls/{n}/checks/trigger`) instead of redriving
  expired deliveries.

## Full-Stack Review + Cedar Enforce Compose & E2E Runbook

`deploy/compose.fullstack-debug.yaml` defaults to `trunk` / `cedar=off` /
`ci_checks=false` so existing trunk debug workflows (`scripts/deploy/fullstack-debug.sh smoke`)
stay 100% unchanged. Review + Cedar enforce + real Buck2 CL builds are exercised
end-to-end by `scripts/deploy/cl-e2e-smoke.sh`.

### Prerequisites

1. Docker Engine + `docker compose` v2 reachable (`DEP-02`).
2. Local `libra` CLI on `PATH`, `/dev/fuse` accessible, and sibling checkouts
   `../mega2`, `../megaui`, `../scorpiofs`, and `../libra` present (`DEP-CLB-03`).
3. Parent mount point of `${SCORPIO_HOST_STORE_DIR}` (defaulting under
   `.tmp/test-infra/cl-e2e/${RUN_ID}/scorpio-store`) has `shared` mount
   propagation (`findmnt -no PROPAGATION -T ...`).

### Offline Self-Test & Live 15-Container Execution

```bash
# 1. Offline syntax & RUN_ID boundary self-test
bash -n scripts/deploy/cl-e2e-smoke.sh && bash scripts/deploy/cl-e2e-smoke.sh --self-test

# 2. Full 15-container Review + Cedar Enforce + real Buck2 CL E2E smoke test
RUN_ID="cl-e2e-$(date -u +%H%M%S)" bash scripts/deploy/cl-e2e-smoke.sh
```

What `cl-e2e-smoke.sh` verifies across an isolated `orion2-${RUN_ID}` stack:

1. **Step 1 (CL Create & Automatic Buck2 Build):** Seeds `/.mega_cedar.json`
   with `clbdev` (`viewRepo` + `editMergeRequest`) and `clbreadonly` (`viewRepo`
   only), registers the Orion2 webhook in `mega2`, pushes an offline Starlark
   Buck2 CL via real `libra push`, and asserts `orion-worker` (`libra`) fetches
   `refs/cl/<link>`, runs real `buck2 build //:`, and updates `mega2` Merge Box
   to `CiStatus = PASSED` (`head_revision = 1`, `MERGEABLE`).
2. **Step 2 (`megaui` Real Session BFF & Live SSE):** Verifies `/api/mega/cls`,
   `/api/mega/cls/1`, `/api/mega/cls/1/checks`, and
   `/api/mega/orion/attempts/{attemptId}/logs` SSE chunks containing real Buck2
   output (`CL_E2E_BUCK2_STEP1_LOG_OK` and `BUILD SUCCEEDED`).
3. **Step 3 (CSRF, Enforced Cedar Separation & Idempotent Trigger):** Asserts
   `POST /checks/trigger` rejects missing `Origin` (`403`), forged `Host`
   (`403`), read-only Cedar user (`403`), and missing `Idempotency-Key` (`400`),
   and accepts an authorized developer with idempotent replay of `taskId`.
4. **Step 4 (Broken Push Invalidation & B3 Merge Gate):** Pushes a broken `BUCK`
   commit to the same CL (`head_revision = 2`), asserts previous CI is
   invalidated and new Buck2 fails (`FAILED`, `UNMERGEABLE`), and verifies merge
   is rejected with HTTP `409` on both direct `mega2` and `megaui` (`409 MEGA_CONFLICT`).
5. **Step 5 (Fix Push & Merge via `megaui`):** Pushes a fixing commit
   (`head_revision = 3`), waits for `PASSED`/`MERGEABLE`, merges via `megaui`
   `POST /api/mega/cls/1/transition`, and confirms the CL transitions to `Merged`
   and the marker file lands on `main`.
6. **Zero-Residual Teardown:** An `EXIT`/`INT`/`TERM` trap always runs
   `docker compose -p "orion2-${RUN_ID}" down -v --remove-orphans`, removes
   ephemeral `0700` state/secrets, and asserts zero leftover containers, volumes,
   or networks.

## Troubleshooting

| Symptom | Likely Cause | Action |
|---|---|---|
| `GET /api/v1/cl/{link}/ci-authz` returns `403 ci_authz_policy_not_enforced` | `mega2` running with `[cedar].enforcement = "off"` or `"shadow"` | Set `MEGA_CEDAR__ENFORCEMENT=enforce` and ensure `/.mega_cedar.json` is populated on `main` |
| `POST /api/mega/...` returns `403 CSRF_ORIGIN_REJECTED` | Missing/mismatched `Origin` header vs `APP_BASE_URL`/`BETTER_AUTH_URL`/`BETTER_AUTH_TRUSTED_ORIGINS` | Send a matching canonical `Origin` header; configure `BETTER_AUTH_TRUSTED_ORIGINS` rather than relying on `Host` |
| `POST /v1/integrations/mega2/cl-webhooks` returns `401 invalid_signature` | Secret mismatch, clock skew `> 300s`, or proxy altering path/headers | Verify `ORION_MEGA2_CL_WEBHOOK_SECRET*` matches the registered `mega2` webhook secret, check NTP clock sync, and confirm `deploy/nginx.conf` preserves `X-Mega-*` headers |
| `mega2` webhook fails to reach `orion-server` in Docker bridge | `[webhook_delivery]` defaults to public HTTPS only | For isolated bridge test stacks only, set `MEGA_WEBHOOK_DELIVERY__ALLOW_HTTP=true` and `MEGA_WEBHOOK_DELIVERY__ALLOWED_PRIVATE_CIDRS=<bridge-subnet>` |
| `POST /v1/tasks` or `POST /v1/tasks/{id}/retry` returns `409 stale_head_revision` | CL received a newer push (`head_revision` advanced) | Refresh CL checks from `megaui` and trigger a build for the latest `head_revision` |
| `POST /api/v1/cl/{link}/merge` returns `409` (`ci status check is ...`) | Current `head_revision` CI is `PENDING`/`RUNNING`/`FAILED`/`INVALIDATED` | Inspect `/api/mega/cls/{n}/checks` and live attempt logs, push a fix or retry, and wait for `CiStatus = PASSED` |
| `orion-worker` fails CL checkout with `commit_not_found` | `ORION_WORKER_WORKSPACE_BACKEND` left as `scorpiofs`, or `mega2` PAT/URL missing | Switch worker to `ORION_WORKER_WORKSPACE_BACKEND=libra` and configure `ORION_WORKER_MEGA2_BASE_URL`, `_USERNAME`, and `_TOKEN_FILE` |
| Callbacks stuck in `dead_letter` after `> 300s` outage | Retry count exhausted (`20` attempts) during downstream outage | Restore downstream connectivity and invoke `POST /v1/integrations/mega2/outbox/redrive` (or `redrive_dead_letter_cl_webhooks`) within the 7-day window |
