# orion-worker Containerized Test Deployment

For an existing Linux MegaUI review stack, use the companion Mega2 checkout's
`docs/orion-compose.md`. It builds `deploy/Dockerfile.worker` at the
`scorpio-runtime` target for the ScorpioFS backend. The default final
`runtime` stage still includes Libra. Keep `compose.fullstack-debug.yaml`
for the standalone debug topology.

This document describes the containerized build-worker images, runtime
configuration, `scorpiofs` / optional `libra` workspace integration,
full-stack debug Compose topology, and restart/stream-break recovery runbooks
used by `orion2`'s isolated test deployments.

> **Scope & Security Boundary:** This deployment profile delivers the
> containerized test execution path for `PT-05`
> ([plan-20261120-worker-runner.md](../plan/plan-20261120-worker-runner.md)).
> Production multi-tenant host security hardening (cgroup v2 limits, tmpfs/disk
> quotas, `pivot_root`/namespace hardening, and KVM VM isolation) is explicitly
> deferred to `DEFER-WK-02`/`06`/`08` and `PT-08` in
> [plan-long.md](../plan/plan-long.md). For control-plane `ORION_ALLOW_CONTAINER_BRIDGE=1`
> details see [server.md](server.md); for local CI integration targets see
> [ci.md](ci.md).

## Container Image Roles

All three `orion2` container build definitions use multi-stage
`rust:1.98-slim-bookworm` -> `debian:bookworm-slim` builds with locked
dependencies (`--locked`) and contain zero embedded secrets or private paths.
Each builds from this repository alone, for `linux/amd64` and `linux/arm64`:

| Dockerfile | Installed Binaries | Role |
|---|---|---|
| `deploy/Dockerfile.server` | `/usr/local/bin/orion-server` | Control-plane API/WS/SSE server; built-in `HEALTHCHECK` runs `orion-server health-check --ready` |
| `deploy/Dockerfile.worker` | `/usr/local/bin/orion-worker`, `/usr/local/bin/orion-mst2-fixture`, `/usr/local/bin/libra` (built headless from the public Libra commit pinned as `LIBRA_COMMIT`) | Connects to `orion-server` `/v1/workers`, manages `scorpiofs` / `libra` attempt workspaces, drives `buck2-agent`, and provides the offline canonical MST/2 fixture binary |
| `deploy/Dockerfile.buck2` | `/usr/local/bin/orion-worker`, `/usr/local/bin/buck2` (pinned `2026-10-31`, SHA-256 verified) | Resident `orion-worker buck2-agent --listen 0.0.0.0:2730 --state-root /var/lib/orion-buck2-state` executor with `HEALTHCHECK` probing `http://127.0.0.1:2730/health` (returns HTTP `503` when degraded) |

The Libra client is compiled rather than downloaded because
`download.libra.tools` keeps only its newest few releases, and their Linux
binaries need a newer glibc than `bookworm` provides. To update it, change
`LIBRA_VERSION` and `LIBRA_COMMIT` together; the build fails if they disagree.
CI tests with the runner's own Libra, so first put the new version on `PATH` and
run `cargo test -p orion-worker --test libra_to_buck2 -- --ignored`.

All three images run as UID/GID `10001` (`orion`) and own their state
directories, so empty named volumes mounted there are writable. Mounted secret
files must be readable by that user, and `buck2` must be able to write to the
workspace it builds. The two test stacks below override the user with `0:0`:
they mount `0600` secrets that belong to the invoking user, and `scorpiofs`
workspaces that belong to root.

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

## Static Worker Compose Topology (`deploy/compose.worker.yaml`)

`deploy/compose.worker.yaml` defines an isolated single-bridge Compose test
network (`orion-worker-net`) with zero `/var/run/docker.sock` mounts and zero
`network_mode: host`. Launch with `-p "orion2-${RUN_ID}"` so every test run
keeps isolated volumes and networks.

### Control-Plane Services

| Service | Image / Build | Purpose |
|---|---|---|
| `postgres` | `postgres:15-alpine` (digest-pinned) | Dedicated `orion2` PostgreSQL database on `orion-worker-net` with `pg_isready` healthcheck |
| `rustfs` | `rustfs/rustfs` (digest-pinned) | Dedicated S3-compatible object store on `orion-worker-net` (`0.0.0.0:9000`) |
| `rustfs-init` | `rustfs/rc:v0.1.36` (digest-pinned) | One-shot storage bootstrap running `scripts/deploy/bootstrap-storage.sh` to create the `orion2` bucket, scoped server identity, and `.readiness/sentinel` |
| `orion-server` | `deploy/Dockerfile.server` (`build.context: ..`) | Control-plane API/WS/SSE server with `ORION_ALLOW_CONTAINER_BRIDGE=1`, secret files mounted read-only from `${ORION_SECRET_DIR}:/run/secrets:ro`, loopback-only host publication (`127.0.0.1:${ORION_SERVER_HOST_PORT:-18080}:8080`), and `orion-server health-check --ready` |

Required secret files under `${ORION_SECRET_DIR}` (mounted read-only at `/run/secrets`):
- `orion_database_url`: bridge-network PostgreSQL DSN matching `postgres` credentials (e.g., `postgres://orion2:<ORION_TEST_PG_PASSWORD>@postgres:5432/orion2`)
- `orion_jwt_hmac_secret`: >= 32-byte HMAC secret shared by `orion-server` and token issuance
- `orion_s3_admin_access_key` / `orion_s3_admin_secret_key`: must match `ORION_TEST_S3_ACCESS_KEY_ID` / `ORION_TEST_S3_SECRET_ACCESS_KEY` passed to `rustfs`
- `orion_s3_access_key_id` / `orion_s3_secret_access_key`: distinct scoped server S3 credentials created by `rustfs-init` and consumed by `orion-server`

### Runner and FUSE Services

| Service | Image / Build | Mounts & Purpose |
|---|---|---|
| `mst2-fixture` | `deploy/Dockerfile.worker` (`orion-mst2-fixture`) | Serves the offline `minimal_buck2` canonical MST/2 snapshot on `:8090` (`GET /health`) |
| `scorpiofs` | `build.context: ../../scorpiofs` (`scorpiofs v0.4.1`) | Dedicated 1:1 CoW FUSE overlay daemon (`/dev/fuse`, `SYS_ADMIN`, `DAC_READ_SEARCH`, `apparmor:unconfined`, `stop_grace_period: 45s`) exporting `${SCORPIO_HOST_STORE_DIR}` with `rshared` propagation |
| `buck2` | `deploy/Dockerfile.buck2` (`orion-worker buck2-agent`) | Resident Buck2 `2026-10-31` executor on `:2730` mounting `${SCORPIO_HOST_STORE_DIR}` (`rslave`), persistent `orion-buck2-state:/var/lib/orion-buck2-state` (retaining `.agent_degraded.json`, `.reconcile_owner.json`, `.inflight_execs`), and shared `orion-worker-attempts:/var/lib/orion-worker/attempts` |
| `orion-worker` | `deploy/Dockerfile.worker` | Connects to `ws://orion-server:8080/v1/workers`, mounts `${SCORPIO_HOST_STORE_DIR}` (`rslave`), shared `orion-worker-attempts:/var/lib/orion-worker/attempts`, private persistent `orion-worker-auth:/var/lib/orion-worker/auth` (`.boot_epoch`, `.worker_dirty_workspaces.json`, per-attempt `0700` auth dirs), and `orion-worker-cache:/var/cache/orion-worker` |

#### Host FUSE Prerequisite (`rshared` / `rslave`) and Shared Volume Cleanup

1. `${SCORPIO_HOST_STORE_DIR}` must be an existing host directory whose parent
   mount point reports `shared` propagation (`findmnt -no PROPAGATION -T ...`),
   and its canonical path must NOT reside under `/var/lib/docker/volumes`.
2. `scorpiofs` binds `${SCORPIO_HOST_STORE_DIR}` with `rshared` so FUSE mounts
   under `/var/lib/scorpiofs/store/workspaces-v3/<uuid>/mount` propagate into
   `buck2` and `orion-worker` (`rslave`).
3. Both `orion-worker` and `buck2` mount `orion-worker-attempts` at the same
   container path `/var/lib/orion-worker/attempts`. Only `orion-worker` creates
   and deletes `/var/lib/orion-worker/attempts/<attempt_id>` and `scorpiofs`
   workspaces, and only after `buck2-agent` confirms process-group stop (`ESRCH`)
   and `cleanup_ok=true`; otherwise the workspace is preserved across restarts
   and the worker enters `Degraded` until explicit operator recovery.

#### One-Shot Static Compose Startup

```bash
export RUN_ID="wk-smoke-$(date -u +%Y%m%dt%H%M%Sz)"
docker compose -p "orion2-${RUN_ID}" -f deploy/compose.worker.yaml up -d --build --wait
# Teardown (removes containers, network, and volumes):
docker compose -p "orion2-${RUN_ID}" -f deploy/compose.worker.yaml down -v --remove-orphans
```

## Offline Four-Container Smoke Test (`scripts/deploy/worker-compose-smoke.sh`)

`scripts/deploy/worker-compose-smoke.sh` exercises the complete offline
`orion-server` -> `orion-worker` -> `scorpiofs` (`mst2-fixture`) -> `buck2`
build pipeline on an isolated Docker Compose bridge network (`orion2-${RUN_ID}`).

### Prerequisites (`DEP-02` & `DEP-WK-04`)

1. Docker Engine and `docker compose` v2 are reachable (`DEP-02`).
2. `/dev/fuse` is present and accessible to the invoking user, the sibling
   checkout `../scorpiofs/Dockerfile` exists, and the parent mount point of
   `${SCORPIO_HOST_STORE_DIR}` (defaulting to
   `.tmp/test-infra/worker-smoke/${RUN_ID}/scorpio-store`) reports `shared`
   propagation via `findmnt -no PROPAGATION -T ...` and does not reside under
   `/var/lib/docker/volumes` (`DEP-WK-04`).
3. If any prerequisite is missing, the script prints `BLOCKED: <DEP-...>` and
   exits non-zero without starting containers.

### Running the Offline Positive Flow

```bash
RUN_ID="wk12-smoke-$(date -u +%Y%m%dt%H%M%Sz)" bash scripts/deploy/worker-compose-smoke.sh
```

What it verifies:
- Generates ephemeral `0600` test credentials and `runtime.env` inside a `0700`
  directory under `.tmp/test-infra/worker-smoke/${RUN_ID}/`.
- Launches the entire static Compose stack with `-p "orion2-${RUN_ID}" --env-file ... up -d --build --wait`.
- Runs `scorpio --config-path ... config validate` inside the built `scorpiofs` container.
- Submits `//smoke:ok` against `orion-server`, waits for `status=succeeded`,
  verifies `GET /v1/attempts/{attempt_id}/targets` contains `status=success`,
  reads non-empty build output over `GET /v1/attempts/{attempt_id}/logs` (SSE),
  and confirms the `buck2` container observes the live `scorpiofs` FUSE mount
  under `/var/lib/scorpiofs/store/workspaces-v3/` via `rslave` propagation.
- Exercises real negative paths:
  - Submits `//smoke:fail`, waits for `status=failed`, and verifies non-empty
    completed SSE failure diagnostics (`orion2 buck2 smoke intentional failure`).
  - Submits an unknown `commit_sha`, verifies live `scorpiofs` returns HTTP
    `500` `SNAPSHOT_ERROR`, confirms the task fails closed (`status=failed`,
    never falling back to `latest`), and confirms `orion-worker` immediately
    destroys the leftover `MountState::Failed` entry (`GET /v3/workspaces`
    returns `[]`).
- Exercises CoW isolation, triple empty-state verification, and restart recovery:
  - Runs two consecutive builds against the same fixed MST/2 `view_id`, writing
    a temporary probe file into Build 1's CoW workspace and verifying Build 2
    sees zero cross-build residue.
  - Verifies triple empty state after task completion: `GET /v3/workspaces`
    returns `[]`, `<store>/workspaces-v3` is empty, and `buck2`'s
    `/var/lib/orion-buck2-state` has zero attempt isolation subdirs, zero
    `.agent_degraded.json`, and an empty `.inflight_execs` directory.
  - Restarts `scorpiofs` (clearing in-memory workspace entries), seeds an
    unmounted orphan directory under `<store>/workspaces-v3/`, restarts
    `orion-worker` (`worker_boot_seq=2`), confirms startup disk-scan
    reconciliation removes the unmounted orphan, runs a post-restart
    `//smoke:ok` build to `status=succeeded`, and re-verifies the triple empty
    state.
- On both success and failure, an `EXIT`/`INT`/`TERM` trap tears down the stack
  with `docker compose -p "orion2-${RUN_ID}" --env-file ... down -v --remove-orphans`,
  verifies zero leftover containers/volumes/networks, and removes the temporary
  `.tmp/test-infra/worker-smoke/${RUN_ID}/` directory.

### `scorpiofs` Restart Recovery & Long-Running Store Maintenance

- **After a `scorpiofs` container crash or restart**: `scorpiofs` keeps its
  `/v3/workspaces` registry in memory, so restarting `scorpiofs` clears
  `GET /v3/workspaces` even if directories or stale FUSE mounts remain on disk
  under `<store>/workspaces-v3/`. Always restart `orion-worker` after restarting
  `scorpiofs`: `orion-worker` first runs `POST /v1/reconcile` against
  `buck2-agent`, then executes `reconcile_startup(true)` to sweep
  `<store>/workspaces-v3/`.
  - Unmounted residual directories under `<store>/workspaces-v3/` are removed
    automatically, allowing subsequent builds to proceed normally.
  - Any live (`FUSE_SUPER_MAGIC`) or stale (`ENOTCONN`) FUSE mount detected on
    disk fails closed into `Degraded` and refuses new tasks until cleared. To
    recover, either tear down and recreate the isolated stack with
    `docker compose -p "orion2-${RUN_ID}" --env-file ... -f deploy/compose.worker.yaml down -v --remove-orphans`,
    or run the offline recovery sequence:
    1. Stop `orion-worker` first (`docker compose ... stop orion-worker`) so
       `.worker_instance.lock` is released (running `clear-dirty-state` while
       `orion-worker` is live is refused with `EWOULDBLOCK`).
    2. On the host, lazy-unmount any stale FUSE mount under
       `${SCORPIO_HOST_STORE_DIR}/workspaces-v3/` (`umount -l <mountpoint>`),
       remove the residual unmounted directory, and confirm `scorpiofs` reports
       zero active workspaces (`[]`) via the Compose network:
       `docker compose -p "orion2-${RUN_ID}" --env-file "${RUNTIME_ENV}" -f deploy/compose.worker.yaml exec -T scorpiofs curl -fsS http://127.0.0.1:2725/v3/workspaces`
       (in `deploy/compose.fullstack-debug.yaml`, `scorpiofs` is also published
       on the host at `http://127.0.0.1:2725/v3/workspaces`). If `buck2-agent`
       is also degraded, clear any leftover build directories and run
       `docker compose -p "orion2-${RUN_ID}" --env-file "${RUNTIME_ENV}" -f deploy/compose.worker.yaml exec -T buck2 orion-worker buck2-agent --state-root /var/lib/orion-buck2-state clear-degraded --verify-clean --agent-url http://127.0.0.1:2730`
       first.
    3. Run offline dirty-state verification and cleanup while `orion-worker` is
       stopped:
       ```bash
       docker compose -p "orion2-${RUN_ID}" --env-file "${RUNTIME_ENV}" -f deploy/compose.worker.yaml \
         run --rm --no-deps --entrypoint /usr/local/bin/orion-worker orion-worker \
         clear-dirty-state --verify-clean \
         --buck2-agent-url http://buck2:2730 \
         --work-root /var/lib/orion-worker \
         --cache-root /var/cache/orion-worker \
         --workspace-backend scorpiofs \
         --scorpio-endpoint http://scorpiofs:2725 \
         --scorpio-store-root /var/lib/scorpiofs/store
       ```
    4. Start `orion-worker` again (`docker compose ... start orion-worker`).
- **Long-running `scorpiofs` store cleanup**: per-task FUSE workspaces,
  `<cwd>/buck-out/<attempt_iso>`, and `/var/lib/orion-buck2-state/<attempt_iso>`
  are destroyed at the end of every cleanly stopped attempt and do not
  accumulate. Only the shared read-only MST/2 blob/snapshot cache under
  `${SCORPIO_HOST_STORE_DIR}/mst2-cache/` grows slowly with unique historical
  commits. To reclaim disk space during a maintenance window:
  1. Stop `orion-worker` so no new workspaces are created.
  2. While `scorpiofs` is still running, confirm zero active workspaces (`[]`)
     inside the Compose network via
     `docker compose -p "orion2-${RUN_ID}" --env-file "${RUNTIME_ENV}" -f deploy/compose.worker.yaml exec -T scorpiofs curl -fsS http://127.0.0.1:2725/v3/workspaces`
     (or `curl -fsS http://127.0.0.1:2725/v3/workspaces` on the host when using
     `deploy/compose.fullstack-debug.yaml`).
  3. Stop `scorpiofs`, and confirm no FUSE mounts remain under
     `${SCORPIO_HOST_STORE_DIR}/workspaces-v3/`.
  4. Remove `${SCORPIO_HOST_STORE_DIR}/mst2-cache/`.
  5. Start `scorpiofs` (wait until healthy), then start `orion-worker`.

### Switching to the Optional `libra` Workspace Backend

For unpublished historical commits or unmerged CLs not served by upstream MST/2,
`orion-worker` supports switching from the default `scorpiofs` backend to
`libra`:

1. Set `ORION_WORKER_WORKSPACE_BACKEND=libra` and configure
   `ORION_WORKER_MEGA2_BASE_URL` (plus optional `ORION_WORKER_MEGA2_USERNAME`
   and `ORION_WORKER_MEGA2_TOKEN_FILE` pointing to a `0600` token file).
2. Keep the shared volume `orion-worker-attempts` mounted at
   `/var/lib/orion-worker/attempts` on both `orion-worker` and `buck2`, and keep
   the private volume `orion-worker-auth` mounted at `/var/lib/orion-worker/auth`
   exclusively on `orion-worker` (never shared with `buck2`).
3. Validate the env file before starting with
   `orion-worker check-env-file <env-file>`.

### Troubleshooting

- `BLOCKED: DEP-WK-04 (parent mount ... does not have shared propagation)`: run
  the smoke script with `SCORPIO_HOST_STORE_DIR` pointing to a directory under a
  `shared` host mount (never under `/var/lib/docker/volumes`), or enable shared
  mount propagation on the parent mount point (`mount --make-rshared <mount>`).
- **Failed builds (`//smoke:fail` or user target failures)**: inspect the
  completed SSE stream at `GET /v1/attempts/{attempt_id}/logs` (with a
  `log.read` token) and `GET /v1/attempts/{attempt_id}/targets` for the failing
  target diagnostics; `orion-worker` cleans up the attempt workspace after the
  failed build stops cleanly.
- **Unknown `commit_sha` / `500 SNAPSHOT_ERROR`**: when `scorpiofs` cannot
  resolve the fixed `namespace_view_id` for a `commit_sha`, it responds with
  HTTP `500 SNAPSHOT_ERROR` and leaves a `MountState::Failed` entry in memory.
  `orion-worker` strictly fails the attempt closed (never falling back to
  `latest`), records the correlated `HTTP 500` `SNAPSHOT_ERROR` diagnostic on
  the attempt's SSE log stream, and immediately diffs and destroys only the
  newly created `Failed` entry under its exclusive control lock (leaving any
  other unrelated active workspaces untouched; in the isolated single-worker
  smoke stack `GET /v3/workspaces` returns `[]`). Verify that the commit has
  been published to the upstream MST/2 service (or switch to the optional
  `libra` backend for unpublished history/CL commits).
- On unexpected test failure, the trap automatically prints `compose ps -a` and
  recent logs from `orion-server`, `mst2-fixture`, `scorpiofs`, `buck2`, and
  `orion-worker` before tearing down the isolated project.

## Full-Stack Local Debug Compose (`deploy/compose.fullstack-debug.yaml`)

`deploy/compose.fullstack-debug.yaml` defines a single isolated Docker bridge
network (`fullstack-debug-net`, zero `network_mode: host`, zero `docker.sock`)
for local multi-repository debugging. All credentials are strictly parameterized
via `${VAR:?}` (injected via `--env-file`), and every host-published port binds
only to `127.0.0.1`.

### `mega2` Service Group (MST/2 Enabled)

- **`mega2-postgres`**, **`mega2-redis`**, **`mega2-rustfs`**, and
  **`mega2-rustfs-init`**: dedicated data-plane backing services for `mega2`
  with health checks and one-shot bucket initialization (`mega2`).
- **`mega2`** (built from sibling `../mega2/Dockerfile`): runs with
  `MEGA_MST2__ENABLED=true`, trunk push policy, and local anonymous Git HTTP on
  the isolated bridge network (`http://mega2:8000`), published only to
  `127.0.0.1:9000` (overridable via `MEGA2_HOST_PORT`) with health probe
  `GET /api/v2/snapshots/capabilities`. Supply URI-safe (e.g., hex/alphanumeric)
  values for `MEGA2_PG_PASSWORD` since it is interpolated into PostgreSQL
  connection URIs.

### `megaui` Service Group (`127.0.0.1:7001` & `127.0.0.1:7002`)

- **`megaui-db-init`** (built from `../megaui/apps/web/Dockerfile`, target
  `db-init`): one-shot database bootstrap creating the `megaui` database on
  `mega2-postgres` and running `drizzle-kit migrate`.
- **`megaui-collab`** (built from `../megaui/apps/collab-server/Dockerfile`):
  collaboration server published only to `127.0.0.1:7002` (health probe
  `GET /health`), parameterized via `${MEGAUI_COLLAB_TOKEN:?}`.
- **`megaui`** (built from `../megaui/apps/web/Dockerfile`, target `runner`):
  Next.js standalone web app published only to `127.0.0.1:7001` (health probe
  `GET /api/health`), parameterized via `${MEGAUI_AUTH_SECRET:?}`,
  `${MEGAUI_COLLAB_TOKEN:?}`, and `${MEGAUI_MAIL_BEARER:?}`.
- **Boundary with `INT-14`～`INT-20`**: this Compose topology delivers local
  full-stack debug infrastructure and health readiness for `megaui` /
  `megaui-collab`; browser build-page to Orion2 BFF wiring is tracked separately
  under `plan-20261119-mega-integration.md` (`INT-14`～`INT-20`).

### `orion-server` Service Group (`127.0.0.1:8080`, `GC-13` Isolated Storage)

- **`orion-postgres`**, **`orion-rustfs`**, and **`orion-rustfs-init`**:
  strictly separated from `mega2-postgres` and `mega2-rustfs` (`GC-13`), using
  dedicated volumes (`orion-pgdata`, `orion-rustfsdata`), dedicated credentials
  (`${ORION_PG_PASSWORD:?}`, `${ORION_S3_ACCESS_KEY:?}`,
  `${ORION_S3_SECRET_KEY:?}`), and dedicated bucket `orion2` by default
  (overridable via `ORION_S3_BUCKET`, initialized via
  `scripts/deploy/bootstrap-storage.sh` against `http://orion-rustfs:9000`,
  never shared with `mega2`).
- **`orion-server`** (built from `deploy/Dockerfile.server`): enables
  `ORION_ALLOW_CONTAINER_BRIDGE=1`, mounts `${ORION_SECRET_DIR:?}:/run/secrets:ro`,
  enforces `GC-13` at startup by verifying `ORION_DATABASE_URL_FILE` targets
  strictly `orion-postgres:5432` before `exec /usr/local/bin/orion-server`,
  uses dedicated `http://orion-rustfs:9000`, and publishes only
  `127.0.0.1:8080` (overridable via `ORION_SERVER_HOST_PORT`) with readiness
  probe `orion-server health-check --ready` (`GET /v1/ready`).

### Runner & FUSE Service Group (`scorpiofs`, `buck2`, `orion-worker`)

- **`scorpiofs`** (built from `../../scorpiofs`): connects upstream to live
  `SCORPIO_MST2_BASE_URL=http://mega2:8000`, mounts `${SCORPIO_HOST_STORE_DIR:?}`
  at `/var/lib/scorpiofs/store` with `rshared` propagation (`/dev/fuse`,
  `SYS_ADMIN`, `DAC_READ_SEARCH`, `apparmor:unconfined`), and publishes only
  `127.0.0.1:2725` (overridable via `SCORPIO_HOST_PORT`).
- **`buck2`** (built from `deploy/Dockerfile.buck2`): mounts
  `${SCORPIO_HOST_STORE_DIR:?}` with `rslave` propagation, persists agent
  control state in named volume `orion-buck2-state:/var/lib/orion-buck2-state`,
  and shares `orion-worker-attempts:/var/lib/orion-worker/attempts` with
  `orion-worker` (internal-only `http://buck2:2730/health`, not published to the
  host).
- **`orion-worker`** (built from `deploy/Dockerfile.worker`): mounts `${SCORPIO_HOST_STORE_DIR:?}` (`rslave`),
  shared `orion-worker-attempts:/var/lib/orion-worker/attempts`, and private
  persistent volume `orion-worker-auth:/var/lib/orion-worker/auth` (storing
  `.boot_epoch` and `.worker_dirty_workspaces.json`, never mounted in `buck2`).
  Connects to `ws://orion-server:8080/v1/workers`, `http://scorpiofs:2725`,
  `http://buck2:2730`, and `http://mega2:8000` (for optional `libra` backend).

### Full-Stack Loopback Debug Ports (All Bound to `127.0.0.1`)

| Service | Default Host Address | Container Port | Health / Readiness Endpoint |
|---|---|---|---|
| `megaui` | `127.0.0.1:7001` | `7001` | `GET /api/health` |
| `megaui-collab` | `127.0.0.1:7002` | `7002` | `GET /health` |
| `orion-server` | `127.0.0.1:8080` | `8080` | `GET /v1/ready` |
| `mega2` | `127.0.0.1:9000` | `8000` | `GET /api/v2/snapshots/capabilities` |
| `scorpiofs` | `127.0.0.1:2725` | `2725` | `GET /health` |

All other services (`mega2-postgres`, `mega2-redis`, `mega2-rustfs`,
`orion-postgres`, `orion-rustfs`, `buck2`, `orion-worker`) remain strictly
internal to `fullstack-debug-net` with zero host port exposure, zero
`/var/run/docker.sock` mounts, and zero `network_mode: host`.

### Full-Stack Lifecycle Management (`scripts/deploy/fullstack-debug.sh`)

`scripts/deploy/fullstack-debug.sh` manages the `deploy/compose.fullstack-debug.yaml`
stack with unified Compose project naming (`-p "orion2-${RUN_ID}"`), strict
prerequisite checks (`DEP-02`, `DEP-WK-04`, `DEP-WK-05`), and ephemeral
`0700`/`0600` credentials under `.tmp/test-infra/fullstack-debug/${RUN_ID}/`:

```bash
# Start all 15 services and print loopback debug URLs
RUN_ID="debug-local-1" bash scripts/deploy/fullstack-debug.sh up

# Tear down from the same or a clean new shell (removes containers, volumes,
# networks, shared scorpio-store directory, and runtime state directory)
RUN_ID="debug-local-1" bash scripts/deploy/fullstack-debug.sh down

# Run the automated 6-service health + mega2 push + real //smoke:ok e2e smoke
# test with automatic trap teardown (default scorpiofs MST/2 backend)
RUN_ID="wk26-e2e" bash scripts/deploy/fullstack-debug.sh smoke

# Run the full-stack smoke test with the optional libra workspace backend
# (shared /var/lib/orion-worker/attempts between orion-worker and buck2)
RUN_ID="wk35-libra" bash scripts/deploy/fullstack-debug.sh smoke --backend libra
```

- **`smoke` 6-service health probes, live `mega2` push & end-to-end build**:
  `smoke` atomically reserves daemon lock network `orion2-${RUN_ID}__smoke_lock`,
  launches the isolated stack via `up`, binds an `EXIT`/`INT`/`TERM` trap that
  invokes `RUN_ID="${RUN_ID}" bash scripts/deploy/fullstack-debug.sh down` on
  both success and failure, and then executes two verification stages:
  1. **Six core service health endpoints (direct HTTP `200`, no redirects)**:
     - `mega2`: `GET http://127.0.0.1:9000/api/v2/snapshots/capabilities`
     - `megaui`: `GET http://127.0.0.1:7001/api/health`
     - `megaui-collab`: `GET http://127.0.0.1:7002/health`
     - `orion-server`: `GET http://127.0.0.1:8080/v1/ready`
     - `scorpiofs`: `GET http://127.0.0.1:2725/health`
     - `buck2` (internal bridge network): `GET http://buck2:2730/health`
  2. **Live `mega2` -> (`scorpiofs` MST/2 | `libra` shared volume) -> `orion-server` -> `orion-worker` -> `buck2` end-to-end build**:
     - Clones `http://127.0.0.1:9000/project`, commits and pushes
       `crates/orion-worker/tests/fixtures/minimal_buck2/` to `refs/heads/main`.
       - Under `--backend scorpiofs` (default), captures the 40- or 64-char
         lowercase hex monorepo root `commit_sha`
         (`git ls-remote http://127.0.0.1:9000/ refs/heads/main`) whose
         `sha256("mega.mst2.namespaceview\0" || commit_sha)` matches `mega2`'s
         MST/2 `namespace_view_id` for `scope="/project"`.
       - Under `--backend libra`, sets `ORION_WORKER_WORKSPACE_BACKEND=libra`
         and captures the `/project` subtree `commit_sha`
         (`git ls-remote http://127.0.0.1:9000/project refs/heads/main`) so
         `orion-worker` fetches `/project` via `libra` into the shared volume
         `/var/lib/orion-worker/attempts/<attempt_id>/src` while isolating
         per-attempt temporary auth under private `/var/lib/orion-worker/auth/<attempt_id>`
         (never mounted into `buck2`).
     - Dynamically issues short-lived scoped HTTP JWTs (`task.write`,
       `task.read`, `log.read`) via `scripts/deploy/issue-token.py` into `0600`
       files under `.tmp/test-infra/fullstack-debug/${RUN_ID}/tokens/`.
     - Submits `POST /v1/tasks` with `source = { repo_path: "/project", commit_sha, ref_name: "main" }`
       and `targets = ["//smoke:ok"]`, asserts `status=succeeded`, and verifies a
       non-empty completed SSE stream on `GET /v1/attempts/{attempt_id}/logs`.
     - Post-build cleanup verification (non-overlapping two-stage ownership):
       - Under `--backend scorpiofs`: asserts `GET http://127.0.0.1:2725/v3/workspaces`
         returns `[]`.
       - Under `--backend libra`: asserts **Stage 1** (`buck2-agent`) cleaned
         `buck-out/<attempt_iso>` and `/var/lib/orion-buck2-state/<attempt_iso>`
         (zero attempt dirs / empty `.inflight_execs`), and **Stage 2**
         (`WorkspaceManager` / `LibraFetcher`) cleaned shared
         `/var/lib/orion-worker/attempts` (empty in both `orion-worker` and
         `buck2`) and private `/var/lib/orion-worker/auth` (zero attempt auth
         subdirs or dirty markers, and `/var/lib/orion-worker/auth` absent from
         `buck2`).
     - Expected final line:
       `OK: fullstack-debug.sh smoke 6-service health and e2e build passed (RUN_ID=..., backend=...)`
       followed by `OK: fullstack-debug teardown complete (project=orion2-...)`.

- **Fresh-shell and partial-startup cleanup**: `down` reads
  `.tmp/test-infra/fullstack-debug/${RUN_ID}/runtime.env` (or generates a
  temporary non-secret placeholder `--env-file` if `runtime.env` is absent) so
  `${VAR:?}` interpolation never blocks teardown after a partial startup failure
  or from a clean shell (`env -i`). `down` verifies all three Docker resource
  queries (`ps`, `volume ls`, `network ls`) return empty with exit code `0`
  before removing the shared store and state directory.
- **Partial-startup failure test hook**: setting
  `FULLSTACK_TEST_FAIL_AFTER_DATA_SERVICES=1` during `up` brings up only the
  five data-plane services (`mega2-postgres`, `mega2-redis`, `mega2-rustfs`,
  `orion-postgres`, `orion-rustfs`), writes `partial-up.marker`, prints
  `PARTIAL_UP_SIMULATED`, and exits with code `42` so operators and CI can
  verify clean recovery with `down` for the same `RUN_ID`.

### Dual-Backend Restart, Generation Fence (`409`) & Stream-Break Recovery Verification (`--test-worker-recovery`)

Both live Docker Compose harnesses support `--test-worker-recovery` to exercise
mid-build single-container `orion-worker` restart, live HTTP/NDJSON proxy
stream-break with confirmed `/cancel`, and blocked `/cancel` + crash dual
restart with persistent dirty markers, negative recovery guards, and ordered
`--verify-clean` recovery on real containers. Bidirectional generation fencing
(`409 STALE_RECONCILE_EPOCH` / `409 STALE_WORKER_SESSION`) across both
backends is verified by `cargo test -p orion-worker --test worker_recovery_dual_backend`:

```bash
# scorpiofs topology (deploy/compose.worker.yaml)
RUN_ID="wk37-scp" bash scripts/deploy/worker-compose-smoke.sh --test-worker-recovery

# libra shared-volume topology (deploy/compose.fullstack-debug.yaml)
RUN_ID="wk37-libra" bash scripts/deploy/fullstack-debug.sh smoke --backend libra --test-worker-recovery
```

- **Bidirectional generation fence (`409 STALE_RECONCILE_EPOCH` / `409 STALE_WORKER_SESSION`)**:
  `orion-worker` allocates a strictly monotonic `worker_boot_seq` under the
  non-replaced `.boot_epoch.lock` on every boot and reconciles with `buck2-agent`
  via `POST /v1/reconcile`. `buck2-agent` persists the active owner in
  `.reconcile_owner.json` and checks ownership *before* inspecting active
  executions, so delayed `/v1/reconcile` or `/v1/exec` requests from a
  superseded worker (`boot_seq=1`) are atomically rejected with HTTP `409`
  (`STALE_RECONCILE_EPOCH` / `STALE_WORKER_SESSION`, never `DEGRADED_PRESERVED`)
  without disrupting an active build owned by the newer worker (`boot_seq=2`).
- **Persistent dirty markers across dual restarts**:
  If a build's NDJSON stream breaks and `/cancel` cannot confirm process-group
  `ESRCH` stop + dual-directory cleanup (`UnconfirmedStop`), or if Stage 1
  cleanup of `<cwd>/buck-out/<iso>` / `<state_root>/<iso>` fails
  (`CleanupFailedDegraded`), or if `buck2-agent` crashes with leftover
  `.inflight_execs/*.json` (`spawning` or `running`), both sides persist
  fail-closed markers:
  - `buck2-agent`: `/var/lib/orion-buck2-state/.agent_degraded.json` (serves
    HTTP `503` on `/health` and `DEGRADED_PRESERVED` on `/v1/reconcile` across
    restarts).
  - `orion-worker`: `/var/lib/orion-worker/auth/.worker_dirty_workspaces.json`
    (preserves the live `scorpiofs` workspace or shared
    `/var/lib/orion-worker/attempts/<attempt_id>` directory across restarts and
    refuses new tasks).
- **Ordered `--verify-clean` recovery runbook (hot agent refresh + offline worker clear)**:
  1. Confirm no residual `buck2` processes remain and remove residual
     `buck-out/<iso>`, `<state_root>/<iso>`, and the preserved `scorpiofs`
     workspace (or `/var/lib/orion-worker/attempts/<attempt_id>`).
  2. While `buck2` stays running, run hot clear inside `buck2`:
     `orion-worker buck2-agent --state-root /var/lib/orion-buck2-state clear-degraded --verify-clean --agent-url http://127.0.0.1:2730`
     (note: omitting `--agent-url` while `buck2` is running fails closed with
     `EWOULDBLOCK`; residual `buck-out/<iso>` or live `/proc` PIDs also refuse
     clearing). `GET http://127.0.0.1:2730/health` immediately returns HTTP
     `200` without restarting `buck2`.
  3. Stop `orion-worker` (running `clear-dirty-state` while `orion-worker` holds
     `.worker_instance.lock` fails closed with `EWOULDBLOCK`), then run:
     - `scorpiofs`: `orion-worker clear-dirty-state --verify-clean --buck2-agent-url http://buck2:2730 --work-root /var/lib/orion-worker --cache-root /var/cache/orion-worker --workspace-backend scorpiofs --scorpio-endpoint http://scorpiofs:2725 --scorpio-store-root /var/lib/scorpiofs/store`
     - `libra`: `orion-worker clear-dirty-state --verify-clean --buck2-agent-url http://buck2:2730 --work-root /var/lib/orion-worker --cache-root /var/cache/orion-worker --workspace-backend libra`
  4. Start `orion-worker`; it reconciles clean and resumes accepting tasks.

### Optional private compilation scope

When a task carries a valid, revisioned CL, the worker sends an optional
32-byte `compile_scope` on the internal agent request. It fingerprints the
environment, repo path and CL link. The agent passes a deployment-bound
digest to Buck2 as `orion.compile_scope` only if the operator has configured
`ORION_BUCK2_COMPILE_NAMESPACE` on the agent. Use an independent namespace
and cache volume per trusted deployment. Missing source, a historical
unversioned CL, a legacy worker or a blank namespace leaves the normal
command line intact.

The digest is a routing hint. It grants no authority and makes no assertion
about artifact correctness. Build rules must check toolchain compatibility,
isolate writable state and handle concurrent use and crashes. Attempt
isolation, cancellation and both cleanup directories are unchanged. This
local option has no effect on server dispatch priority.
