# orion-worker Containerized Test Deployment

This document describes the containerized build-worker images, runtime
configuration, and `scorpiofs` integration used by `orion2`'s isolated test
deployments.

## Container Image Roles

All three `orion2` container build definitions use multi-stage
`rust:1.98-slim-bookworm` -> `debian:bookworm-slim` builds with locked
dependencies (`--locked`) and contain zero embedded secrets or private paths:

| Dockerfile | Installed Binaries | Role |
|---|---|---|
| `deploy/Dockerfile.server` | `/usr/local/bin/orion-server` | Control-plane API/WS/SSE server; built-in `HEALTHCHECK` runs `orion-server health-check --ready` |
| `deploy/Dockerfile.worker` | `/usr/local/bin/orion-worker`, `/usr/local/bin/orion-mst2-fixture`, `/usr/local/bin/libra` (from named build context `libra=../libra`) | Connects to `orion-server` `/v1/workers`, manages `scorpiofs` / `libra` attempt workspaces, drives `buck2-agent`, and provides the offline canonical MST/2 fixture binary |
| `deploy/Dockerfile.buck2` | `/usr/local/bin/orion-worker`, `/usr/local/bin/buck2` (pinned `2026-10-31`, SHA-256 verified) | Resident `orion-worker buck2-agent --listen 0.0.0.0:2730 --state-root /var/lib/orion-buck2-state` executor with `HEALTHCHECK` probing `http://127.0.0.1:2730/health` (returns HTTP `503` when degraded) |

## Environment Variables (`deploy/orion-worker.env.example`)

`orion-worker` enforces an authoritative key registry (`WorkerConfig::SUPPORTED_ENV_KEYS`):
any unrecognized `ORION_WORKER_*` or `ORION_JWT_*` variable fails closed at startup
or during `orion-worker check-env-file <path>`.

| Variable | Default / Example | Purpose |
|---|---|---|
| `ORION_ALLOW_CONTAINER_BRIDGE` | `1` (isolated Compose test bridge only) | Explicit opt-in allowing non-loopback `ws://<service-name>:<explicit-port>/v1/workers` URLs inside isolated Docker Compose test networks; unset or non-`1` restricts plaintext `ws://` to loopback/private IP literals (otherwise requiring `wss://`) |
| `ORION_WORKER_SERVER_WS_URL` | `ws://orion-server:8080/v1/workers` | Control-plane WebSocket endpoint (path must be `/v1/workers`) |
| `ORION_WORKER_ID` | `worker-compose-1` | Stable worker identifier registered with `orion-server` |
| `ORION_WORKER_ENVIRONMENT_ID` | `env-compose-1` | Target environment scope bound to worker registration |
| `ORION_WORKER_HOSTNAME` | `orion-worker` | Reported worker hostname |
| `ORION_WORKER_WORK_ROOT` | `/var/lib/orion-worker` | Root containing shared `/attempts`, private `0700` `/auth`, and lock/dirty markers |
| `ORION_WORKER_CACHE_ROOT` | `/var/cache/orion-worker` | Bounded LRU cache root |
| `ORION_WORKER_SCORPIO_STORE_ROOT` | `/var/lib/scorpiofs/store` | Shared `rslave` mount of the `scorpiofs` store root used for startup residue checks |
| `ORION_WORKER_WORKSPACE_BACKEND` | `scorpiofs` (`scorpiofs` \| `libra`) | Attempt workspace provisioning backend |
| `ORION_WORKER_EXECUTOR` | `buck2` (`buck2` \| `fake`) | Build executor (`fake` is only enabled when explicitly configured) |
| `ORION_WORKER_SCORPIO_ENDPOINT` | `http://scorpiofs:2725` | Dedicated 1:1 `scorpiofs` HTTP control endpoint |
| `ORION_WORKER_BUCK2_AGENT_URL` | `http://buck2:2730` | Dedicated resident `buck2-agent` HTTP+NDJSON endpoint |
| `ORION_WORKER_UPLOAD_ARTIFACTS` | `false` | Optional post-build artifact upload to trusted `ORION_WORKER_MEGA2_BASE_URL` |
| `ORION_WORKER_HEARTBEAT_INTERVAL_SECS` | `15` | Business `WsMessage::Heartbeat` cadence |
| `ORION_WORKER_RENEWAL_MARGIN_SECS` | `60` | Proactive credential-renewal reconnect lead time |
| `ORION_WORKER_HTTP_TIMEOUT_SECS` | `30` | HTTP control/probe timeout bound |
| `ORION_WORKER_BUILD_TIMEOUT_SECS` | `600` | Per-attempt build timeout bound |
| `ORION_WORKER_OUTPUT_CHUNK_BYTES` | `4096` | Output chunk size (`256..=65536` bytes in `WorkerConfig`; clamped to `<= 8192` bytes by the remote Buck2 chunker) |
| `ORION_WORKER_OUTPUT_FLUSH_MS` | `100` | Output chunk flush interval (`10..=5000` ms in `WorkerConfig`; clamped to `<= 250` ms by the remote Buck2 chunker) |
| `ORION_WORKER_OUTPUT_MAX_BYTES` | `67108864` | Per-attempt output cap (`64 KiB..=512 MiB` in `WorkerConfig`; clamped to `<= 64 MiB` by the remote Buck2 chunker) |
| `ORION_WORKER_MIN_FREE_SPACE_BYTES` | `536870912` | Minimum free space guard before accepting work |
| `ORION_WORKER_JWT_FILE` | `/run/secrets/orion_worker_jwt` | External JWT secret file path (mutually exclusive with `ORION_WORKER_LOCAL_SIGNING=1`) |
| `ORION_WORKER_LOCAL_SIGNING` | `0` (`1` for local HS256 signing) | Test-only local HS256 signing mode using `ORION_WORKER_JWT_HMAC_SECRET_FILE` |
| `ORION_WORKER_JWT_HMAC_SECRET_FILE` | `/run/secrets/orion_jwt_hmac_secret` | HMAC secret file (>= 32 bytes) when `ORION_WORKER_LOCAL_SIGNING=1` |
| `ORION_WORKER_JWT_TTL_SECS` | `300` | Local-signed JWT TTL (`<= 900` seconds) |
| `ORION_JWT_ISSUER` | `https://orion2.internal/issuer` | Expected/signed JWT issuer |
| `ORION_JWT_AUDIENCE` | `orion.v1.server` | Expected/signed JWT audience |
| `ORION_JWT_CURRENT_KEY_ID` | `orion2-current` | Key ID (`kid`) header when local-signing |
| `ORION_WORKER_CA_FILE` | _(optional)_ | Custom PEM CA bundle for `wss://` control-plane connections |
| `ORION_WORKER_MEGA2_BASE_URL` | _(optional)_ | Trusted Mega2 HTTP(S) base URL for `libra` backend or artifact upload |
| `ORION_WORKER_MEGA2_USERNAME` | _(optional)_ | Mega2 username paired with `ORION_WORKER_MEGA2_TOKEN_FILE` |
| `ORION_WORKER_MEGA2_TOKEN_FILE` | _(optional)_ | Regular file (`<= 16 KiB`) containing single-line Mega2 PAT |

Validate an env file offline without host `/run/secrets/*` files:

```bash
orion-worker check-env-file deploy/orion-worker.env.example
```

## ScorpioFS Example Configuration (`deploy/worker-scorpio.toml.example`)

`deploy/worker-scorpio.toml.example` uses only the supported `scorpiofs v0.4.1`
keys (`[server].store_path`, `[server].log_level`, `[mst2].base_url`,
`[mst2].auth_token`), keeps `auth_token = ""` empty in version control, and
validates directly via `scorpio --config-path deploy/worker-scorpio.toml.example config validate`.
