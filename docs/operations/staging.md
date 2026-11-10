# Staging worker smoke

## Local staging tool provenance

This checkout has no deployed staging environment. The original detached-root,
remote-CI helper contract is therefore implemented as a local source-provenance
fixture. `scripts/deploy/with-staging-tool.sh` checks an independently created,
owner-only expected record before running the explicitly selected smoke mode.
The record binds the RUN_ID, both tool paths, their byte lengths and SHA-256
digests. Relative paths, symlinks, non-regular files, changed sources and public
records fail before the smoke is invoked. On success, the wrapper writes and
reads back a canonical `0600` provenance record in the supplied private RUN_ID
record root. It does not use GitHub Actions, a registry or a production tool pin.

`staging-worker` is a bounded test client for the existing `orion.v1` protocol.
It is not a production runner, does not execute Buck2, and does not belong in the
production image. Its implementation uses only existing contract DTOs and
`CARGO_PKG_VERSION`; it does not duplicate the server lease or session state
machines.

## Trust and credentials

The client uses the lockfile-pinned Tokio, tokio-tungstenite, rustls and
tokio-rustls stack. Both HTTP health and WebSocket registration require TLS.
The endpoint URIs must use `https` and `wss`, the DNS name must match the
certificate, and the root store contains exactly the single CA generated for the
current `RUN_ID`. There is no insecure certificate verifier or native-root
fallback for these connections.

The short-lived runner JWT is read only from `ORION_STAGING_JWT_FD`, which must
be an inherited descriptor numbered 3 or above for an owner-only regular file.
The client does not accept a token through an environment value or command-line
argument. It checks a public HTTP health endpoint, then uses the JWT for the
`runner.connect` WebSocket handshake and the existing `WsMessage::Register` DTO.
Timeouts, HTTP response size, JWT size and CA size are bounded. Output does not
contain tokens, authorization headers, private endpoints, payloads or signing
URLs.

Each smoke mode creates its own run-scoped role, database, bucket, access key and
policy, owned by separate least-privilege credentials, plus a separate JWT HMAC secret. It never resets or
borrows the schema migration ownership of the primary test database. It checks
successful registration and disconnection in PostgreSQL, then proves rejection
of an unrelated CA, wrong scope, expired token, wrong trust domain, unprotected
token descriptor and invalid descriptor. A timeout is not accepted as a
successful rejection.

## Local test trust profiles and resource isolation

The `production_bootstrap` integration target also uses the labels `staging` and
`production-like` for two test-only JWT profiles. Both servers run locally with
RUN_ID-scoped test credentials; the test signs a valid token for each profile,
then verifies that the other profile rejects it. This does not configure or
represent a deployed staging or production environment.

`scripts/test-infra/isolation-test.sh`, called by
`scripts/ci/run-integration.sh`, derives separate PostgreSQL databases, RustFS
buckets and object prefixes from two RUN_IDs. It checks that their sentinels do
not cross, that removing and rebuilding one namespace leaves the other intact,
and that failed setup cleans its resources. The same integration run checks the
server storage identity's allowed prefixes and anonymous PUT, LIST and GET
denial. `RUSTFS_UNSAFE_BYPASS_DISK_CHECK=true` in `docker-compose.test.yml` is a
local test container setting only; it is not a deployment or production
configuration.

## Running

Build the server explicitly and run either focused check under an isolated test
RUN_ID:

```bash
export RUN_ID="prd-20-$(date -u +%Y%m%dt%H%M%Sz)"
cargo build -p orion-server --bin orion-server
export ORION_SERVER_BIN="${PWD}/target/debug/orion-server"
scripts/test-infra/with-run.sh cargo test -p orion-test-support \
  --test staging_worker -- --ignored --test-threads=1 prd20_
```

```bash
export RUN_ID="prd-20-worker-$(date -u +%Y%m%dt%H%M%Sz)"
cargo build -p orion-server --bin orion-server
export ORION_SERVER_BIN="${PWD}/target/debug/orion-server"
scripts/test-infra/with-run.sh scripts/deploy/staging-worker-smoke.sh secure
```

The integration test supplies its own binary through
`CARGO_BIN_EXE_staging-worker`; the server always comes from the explicit
`ORION_SERVER_BIN`. The smoke does not use another crate's `CARGO_BIN_EXE_*` or
a caller-selected server fallback. When run directly it builds only the missing
`staging-worker` binary.

For reproducible CI, the smoke uses a loopback TLS listener and a run-scoped CA;
this is test topology, not production evidence. An approved private test entry
can instead be supplied with `ORION_TEST_STAGING_LISTEN` and a matching
`ORION_TEST_STAGING_SOURCE_CIDR`. The entry must be a unicast private IPv4
address, its certificate must contain that address and `orion2.internal`, and
the source CIDR must be approved separately. The smoke never adds a host address,
disables TLS verification, or changes firewall configuration.

All containers, the server child process, certificates, tokens and temporary
files are removed on success or failure. The surrounding `with-run.sh` removes
the run-scoped database and bucket.

## Protocol smoke

`scripts/deploy/local-staging-core.py` binds a verified local build bundle and
the explicit staging-worker binary into a canonical input snapshot. The snapshot
contains only the bundle and binary digests, candidate/deployment SHA and worker
version. `staging-worker --version` supplies the version without loading runtime
configuration or credentials. The `run` subcommand rechecks these identities,
extracts only the verified server binary into the private RUN_ID directory, then
runs the existing `protocol` smoke below. On success it writes `core-result.json`
with the seven verified health/protocol milestones. These records are local test
evidence, not a deployment or remote provenance attestation.

The `protocol` mode submits one bounded `//app:server` task through the TLS HTTP
proxy, then requires the worker to register, accept exactly one server task, send
ack, write one output chunk, report target success and complete. It uses the
existing `WsMessage` variants and validates the server assignment before acting.
Incoming and outgoing WebSocket buffers, frames and messages are capped; no
unbounded task or log queue is created. The worker closes its socket on success
or error and starts no subprocess.

The smoke checks the final attempt status, target status, committed sequence and
log finalization in the dedicated database. It also checks that the runner and
caller tokens, private entry and output body do not appear in client or server
logs. This is an actual protocol round trip, not a fake adapter or a frame-only
assertion, and it still does not execute Buck2.

```bash
export RUN_ID="prd-58-$(date -u +%Y%m%dt%H%M%Sz)"
cargo build -p orion-server --bin orion-server
export ORION_SERVER_BIN="${PWD}/target/debug/orion-server"
scripts/test-infra/with-run.sh cargo test -p orion-test-support \
  --test staging_worker -- --ignored --test-threads=1 prd58_
```

```bash
export RUN_ID="prd-58-worker-$(date -u +%Y%m%dt%H%M%Sz)"
cargo build -p orion-server --bin orion-server
export ORION_SERVER_BIN="${PWD}/target/debug/orion-server"
scripts/test-infra/with-run.sh scripts/deploy/staging-worker-smoke.sh protocol
```

## Retry, tokens and target rows

The `retry-targets` smoke uses the same TLS proxy, dedicated database, bucket
and WS client as the protocol smoke. It first completes one attempt as failed
after writing a bounded output chunk and a failed target status. It then rejects
expired and wrong-scope retry credentials without creating another attempt,
retries with `task.write`, and completes a distinct attempt with a distinct
lease. The original lease remains released and bound to the original attempt.

Before and after retry, `local-staging-retry.py` reads the original log chunk
and finalized manifest from the run-scoped RustFS bucket, checks their content
and SHA-256, and compares their digests and the committed log cursor with the
snapshot taken before retry. It also reads `/v1/attempts/{attempt_id}/targets`
through the TLS proxy and compares all persisted fields and normalized
timestamps with the actual `target_statuses` rows for both attempts.

`with-local-staging-source.sh` verifies and privately records the retry helper's
SHA-256 before it is called. `with-staging-tool.sh retry-targets` additionally
checks the existing staging source-provenance record and writes its actual
record after a successful smoke. Direct smoke execution uses a caller-created
`ORION_STAGING_RECORD_ROOT`; its temporary source record is removed by the smoke.

```bash
export RUN_ID="prd-64-$(date -u +%Y%m%dt%H%M%Sz)"
cargo build -p orion-server --bin orion-server
cargo build -p orion-test-support --bin staging-worker
export ORION_SERVER_BIN="${PWD}/target/debug/orion-server"
export ORION_STAGING_WORKER_BIN="${PWD}/target/debug/staging-worker"
export ORION_STAGING_RECORD_ROOT="${PWD}/.tmp/test-infra/${RUN_ID}"
mkdir -p "${ORION_STAGING_RECORD_ROOT}"
scripts/test-infra/with-run.sh scripts/deploy/staging-worker-smoke.sh retry-targets
```

`python3 scripts/deploy/test-local-staging-retry.py` covers credential-file
checks, bounded database calls, target JSON/timestamp normalization and log
object comparison. The complete smoke is also registered as
`prd64_retry_preserves_original_logs_and_matches_target_rows` in the
`staging_worker` integration target. No remote registry, deployment target or
GitHub service participates.

## Installed backup and restore

`staging-smoke.sh installed-ops` creates a private RUN_ID fixture, installs the
verified operations helpers into a read-only directory, and invokes backup,
restore and a timer fixture from that installed path. The timer invokes the
same installed helper; it does not use a developer checkout or install a host
service. The two synthetic input members total 12,288 bytes, below the 64 MiB
fixture limit.

The local identity record names the checkout's current HEAD as
`staging_tool_sha`, records each tool's worktree Libra blob and SHA-256, and
reads the record back before running the helper. The HEAD value identifies the
checkout; it does not assert that an uncommitted worktree file is present in
that commit. The separate source-provenance record binds the actual bytes used
for this run. Both the direct smoke and the `with-staging-tool.sh` wrapper path
can write and read their records; temporary backup, restore and source files
are removed after the check.

```bash
export RUN_ID="installed-ops-$(date -u +%Y%m%dt%H%M%Sz)"
ORION_LOCAL_TEST_ONLY=1 \
ORION_EXPECTED_STAGING_TOOL_SHA="$(libra rev-parse HEAD)" \
scripts/deploy/staging-smoke.sh installed-ops
```

This is a local fixture. It uses no GitHub service, registry, production
Environment or remote tool root.

## SSE disconnect and resume

The `sse` smoke runs a real worker producing 201 bounded output chunks through
the same run-scoped TLS proxy. It waits for the attempt's log cursor to exist,
then reads without a resume cursor until chunk 101 and disconnects. A second
connection supplies both `after=101` and `Last-Event-ID: 101`; zero is not a
valid explicit resume cursor. The reader requires chunk 102 through chunk 201
and exactly one completion at sequence 201 before returning.

The three history pages cross the server's 100-item page limit. The client
decodes HTTP chunked transfer encoding and SSE frames incrementally, including
fragments split at arbitrary byte boundaries. Each event must match the
`orion.v1` event type, attempt, sequence, cursor and SSE ID. Buffer, frame,
single-connection byte and socket timeout limits fail closed; it does not retain
the complete HTTP response or an unbounded history page.

```bash
export RUN_ID="prd-65-$(date -u +%Y%m%dt%H%M%Sz)"
cargo build -p orion-server --bin orion-server
cargo build -p orion-test-support --bin staging-worker
export ORION_SERVER_BIN="${PWD}/target/debug/orion-server"
export ORION_STAGING_WORKER_BIN="${PWD}/target/debug/staging-worker"
export ORION_STAGING_RECORD_ROOT="${PWD}/.tmp/test-infra/${RUN_ID}"
mkdir -p "${ORION_STAGING_RECORD_ROOT}"
scripts/test-infra/with-run.sh scripts/deploy/staging-worker-smoke.sh sse
```

`python3 scripts/deploy/test-local-staging-sse.py` covers fragmented HTTP and
SSE frames, chunked decoding, malformed event/error responses and size limits.
`prd65_sse_resumes_three_history_pages_without_duplicates_or_gaps` registers the
actual proxy/worker smoke in the `staging_worker` integration target. No remote
registry, deployment target or GitHub service participates.

## Dependency failure and lock loss

The `dependency-failure` smoke creates one pending task and leaves it pending
throughout the drill. A loopback test-only forwarding proxy injects bounded
stalls into the database and object-store connections. For each dependency,
the real server must report `503` with the `unavailable` readiness contract,
remain alive, and return `200` with `ready` after the same proxy recovers.
The verifier checks that no chunk, manifest, target success or completed
attempt was fabricated while the task was not dispatched.

The drill then terminates the server's dedicated advisory-lock connection by
its run-scoped FNV-1a lock key. The server must exit nonzero within 15 seconds
and close its listener. Replacement server processes and proxy sockets are
closed on both success and failure. These checks exercise the PRD-57 runtime
semantics through the actual local staging server; no real runner or remote
service is used.

```bash
export RUN_ID="prd-16-$(date -u +%Y%m%dt%H%M%Sz)"
cargo build -p orion-server --bin orion-server
cargo build -p orion-test-support --bin staging-worker
export ORION_SERVER_BIN="${PWD}/target/debug/orion-server"
export ORION_STAGING_WORKER_BIN="${PWD}/target/debug/staging-worker"
export ORION_STAGING_RECORD_ROOT="${PWD}/.tmp/test-infra/${RUN_ID}"
mkdir -p "${ORION_STAGING_RECORD_ROOT}"
scripts/test-infra/with-run.sh scripts/deploy/staging-worker-smoke.sh dependency-failure
```

`python3 scripts/deploy/test-local-staging-recovery.py` covers URL/readiness
validation, the run-scoped lock key, stalled forwarding and recovery, and
rejection of forged output. The `staging_worker` target registers the actual
smoke as
`prd16_dependency_faults_recover_and_lock_loss_stops_without_forged_output`.
The helper source is SHA-256 verified and read back before the drill.

## Business heartbeat and reconnect

The `reconnect` mode acknowledges one task and keeps it open for 45 seconds. It
sends a business `WsMessage::Heartbeat` every 20 seconds and after reconnecting;
protocol Ping/Pong frames do not trigger that business message. The smoke reads
the lease before the first business heartbeat to prove Ping/Pong leaves its
expiry unchanged, then verifies the 20-second heartbeat extends it.

After the first renewal, the smoke restarts the TLS proxy. The worker defaults to
at most five reconnect attempts, with a two-second delay before each attempt and
a 10-second bound per attempt. `ORION_STAGING_RECONNECT_DELAY_MS` can set the
delay to 10–2000 ms; the reconnect smoke explicitly uses 2000 ms. The worker
bounds its reconnect protocol to 120 seconds, and the smoke separately applies a
120-second timeout to the worker process. When invoked through `with-run.sh`,
the outer command has a separate timeout, defaulting to 1800 seconds and
configurable up to 3600 seconds. These are upper bounds, not a guarantee that a
proxy will recover within a particular time. The separate TTL recovery smoke
retains its explicit 100 ms retry delay.

Each completed failed reconnect attempt reports only its bounded attempt number
and a fixed stage: connection or upgrade, local Register send, assignment wait
or decoding, assignment mismatch, or attempt timeout. An overall timeout can
cancel an attempt before its outcome is logged. A successful local Register send
is not a server acknowledgement. The reconnect diagnostic output contains at
most five allowlisted lines and excludes raw worker errors and frames. Server
startup failures report fixed reasons without forwarding the server log, both
on initial startup and after the TTL recovery restart. A replacement connection
must receive the same task, attempt and lease identifiers; a different assignment
is rejected. The worker resumes with a business heartbeat and finishes with one
output, target success and complete. The smoke checks a replacement session,
exactly one lease row and the same bounded buffers used by the protocol mode.
The ignored integration test stops its run-scoped proxy, observes a failed
attempt, holds the proxy stopped for at least two seconds, then adds a three-second
startup delay before restarting it. This is an isolated test, not production
evidence.

```bash
export RUN_ID="prd-48-$(date -u +%Y%m%dt%H%M%Sz)"
cargo build -p orion-server --bin orion-server
export ORION_SERVER_BIN="${PWD}/target/debug/orion-server"
scripts/test-infra/with-run.sh cargo test -p orion-test-support \
  --test staging_worker -- --ignored --test-threads=1 prd48_
```

```bash
export RUN_ID="prd-48-worker-$(date -u +%Y%m%dt%H%M%Sz)"
cargo build -p orion-server --bin orion-server
export ORION_SERVER_BIN="${PWD}/target/debug/orion-server"
scripts/test-infra/with-run.sh scripts/deploy/staging-worker-smoke.sh reconnect
```

This is test-client recovery, not a production runner or a server TTL change.

## Lease recovery after a server restart

The `lease-recovery` smoke holds two acknowledged tasks with separate workers.
It expires one lease while its original WebSocket remains connected and verifies
that its `Complete` receives `stale_lease` without writing a chunk, manifest,
target success or attempt completion. The other worker reconnects through the
real TLS/WebSocket path after the server restarts. It sends a `Complete` with a
well-formed but unknown lease ID, verifies `stale_lease`, then completes the
replayed assignment normally. Both checks use existing worker connections, so
testing a stale completion cannot create another dispatch lease.

The restart helper uses the run-scoped database URL and storage credentials
through protected file descriptors. It verifies that the dedicated advisory
lock is released before the original listener stops and is reacquired by the
replacement. The replacement fences the inserted stale session, replays only
the unexpired lease, and leaves the expired attempt incomplete. The final
database checks require exactly the original two lease rows, one recovered
active completion, and no output or target success for the expired attempt.
The helper source is SHA-256 verified and privately read back before execution;
all Compose resources and source records are scoped to the same `RUN_ID` and
removed on both success and failure.

```bash
export RUN_ID="prd-67-$(date -u +%Y%m%dt%H%M%Sz)"
cargo build -p orion-server --bin orion-server
export ORION_SERVER_BIN="${PWD}/target/debug/orion-server"
scripts/test-infra/with-run.sh cargo test -p orion-test-support \
  --test staging_worker prd67_ -- --ignored --test-threads=1
```

This is an isolated local staging drill. It does not contact a registry, a
remote runner, GitHub or a production environment.
