# orion-server

The production `orion-server` binary loads all required configuration before
binding. It creates one `AppState`, with the same PostgreSQL pool and HMAC used
by the HTTP/WS/SSE handlers and an `AwsS3` log store, then serves the existing
`/v1` routes. `/v1/health` is available only after the configured orion2
PostgreSQL database finishes its forward-only migrations and the private object
store accepts a HeadObject probe for `.readiness/sentinel`. Migration or
preflight failure prevents listener creation and exits non-zero without
deleting business data. Migrations retain sqlx's per-migration transaction
semantics; there is no down migration and no access to Mega databases.
Operating-system signal handling is a separate rollout stage; this entrypoint
is not yet a complete production deployment.

`ORION_LOCK_KEY` defaults to `orion2-production` and accepts 1–128 alphanumeric,
dot, underscore, or dash bytes. Tests use keys containing their `RUN_ID`. The
key is hashed into a session advisory lock held by a dedicated, non-pooled
`PgConnection`, not by the request pool and not by a connection with an idle
timeout or maximum lifetime. Startup order is lock → migration → storage
preflight → listener bind. A conflicting process exits before migration,
session fencing, preflight, or binding and does not disturb the original
instance. The watchdog checks the dedicated connection every second with a
five-second probe bound. Lock loss or probe failure triggers shared
cancellation, closes the listener, and exits non-zero. After a restart, the
process reacquires the lock before fencing old sessions.

## Host-network deployment topology

`deploy/compose.yaml` fixes the Compose project name to `orion2` and places the
server, PostgreSQL, RustFS, storage initializer, and nginx proxy on host
networking. No service publishes bridge ports. PostgreSQL, RustFS, and the
server listen only on loopback; PostgreSQL explicitly sets
`listen_addresses=127.0.0.1`. Third-party images are pinned by full digest and
`ORION_SERVER_IMAGE` must also be an immutable digest. `ORION_PROXY_LISTEN` is
required and must be the approved private listen address for the target host;
there is no unapproved public default. Secret files are mounted read-only from
`ORION_SECRET_DIR` and are never rendered by the validation script.

The `orion-server` image runs as UID/GID `10001`. The server's own secret files
must be readable by that user, for example owned by `root:10001` with mode
`0640`, and `ORION_SECRET_DIR` must be traversable by it. The server reports a
file it cannot read as a missing `*_FILE` variable.

The proxy allowlist contains only `/v1/health`, `/v1/tasks` and its task
subpaths, attempt `logs` and `targets`, and the `/v1/workers` WebSocket.
`/v1/ready` and every other path return 404 without proxying. Access logs are
disabled so bearer credentials are not recorded. Forwarding headers and actual
proxy/server/bucket reachability are separate rollout steps.

Run `python3 scripts/deploy/check-proxy.py topology` to check the complete
network, digest, TLS and route snapshots, negative fixtures, and `docker compose
config` rendering. This check does not pull images, start the stack, or prove
an approved host deployment; those require the authorized host and
private-network inputs.

## Private TLS proxy

`ORION_PROXY_SERVER_NAME` and `ORION_PROXY_SOURCE_CIDR` are required. The proxy
accepts exactly one approved private source CIDR and returns 403 to other
sources. A Host other than the approved server name is rejected by closing the
connection. TLS 1.2 and 1.3 are enabled without a session cache; no additional
listener is opened. Compose fixes the container certificate paths to
`/run/secrets/orion_proxy_tls.crt` and `/run/secrets/orion_proxy_tls.key` and
mounts `ORION_SECRET_DIR` read-only.

Before proxy startup or rotation, run `proxy-smoke.sh preflight` with `--cert`,
`--key`, and optionally `--ca`. It requires regular non-symlink files owned by
root or the invoking user, approved certificate permissions, a 0400 or 0600
private key, an unexpired certificate, a matching key pair, and a valid chain
when a CA is supplied. `timedatectl show --property=NTPSynchronized --value`
must return `yes`; an unsynchronized host fails before a container starts.
Certificate, key, NTP, and network diagnostics never print private keys or
bearer tokens.

Rotation replaces the certificate and key, reruns the preflight, and restarts
the proxy. It does not claim hot reload. A client must verify the new leaf
fingerprint and receive a successful HTTPS health response.

`python3 scripts/deploy/check-proxy.py tls` exercises valid, expired,
over-permissive, and unsynchronized fixtures without starting a stack.
`export RUN_ID="prd-53-$(date -u +%Y%m%dt%H%M%Sz)" &&
scripts/test-infra/with-run.sh scripts/deploy/proxy-smoke.sh tls` starts the
pinned nginx container and a loopback fixture upstream. It verifies source
rejection, invalid Host rejection, private HTTPS health, and certificate
rotation, then removes the container, upstream, CA, certificates, and keys.
The fixture upstream is not production-caller or production-deployment
evidence.

## Forwarding and reachability

The proxy uses HTTP/1.1 and explicitly forwards `Authorization`, `X-Request-Id`,
`Last-Event-ID`, and `Upgrade`. A single map turns `Connection` into `upgrade`
only for a WebSocket upgrade request and uses `close` otherwise. No forwarding
headers, DTOs, or payload schemas are changed. Access logging remains disabled,
and debug logging is not used for bearer credentials or payloads.

`python3 scripts/deploy/check-proxy.py forwarding` validates the complete header
snapshot and rejects each missing forwarding directive or enabled access log.
`export RUN_ID="prd-54-$(date -u +%Y%m%dt%H%M%Sz)" &&
scripts/test-infra/with-run.sh scripts/deploy/proxy-smoke.sh forwarding` builds
and starts the real `orion-server` with a dedicated test DB role and S3 identity.
Successful migration, sentinel, and preflight roundtrip prove server-to-bucket
reachability. An authorized task creation through the TLS proxy proves
proxy-to-server reachability and forwards `Authorization` and `X-Request-Id`.
An invalid SSE cursor returns 400, proving `Last-Event-ID` reaches the server,
and a real WebSocket handshake returns 101. The test also scans proxy and server
logs for token, password, and secret canaries. The container, server process,
test identities, tokens, certificates, and other RUN_ID resources are removed
on exit.

## Bounded SSE history

History replay reads at most 100 events per page. The first page is validated
before the response starts; each later page is read only after the previous page
has been drained. There is no all-history `frames` vector or `seen` set. Replay
keeps only the resume cursor, a contiguous chunk high-water mark, and the
completion watermark. Live streaming is constructed after history drains and
uses the final high-water mark, preserving sequence and cursor values without
replaying acknowledged events.

`scripts/deploy/check-streaming.sh history` checks the bounded structure and
runs page-counting tests: 100 outputs require one read, 200 require two, and 205
require three. A resume case starts at event 101 without duplicates. The
`prd25_history_pages_and_resume` integration test replays 205 real DB/RustFS
events and verifies both the full stream and `after=100`, including the final
completion event.

## Live backpressure and keepalive

Out-of-order live events are reordered by sequence and held in a buffer capped
at `orion_logs::HUB_CAPACITY` (256). Overflow closes the stream with the
existing unavailable frame. A known sequence gap has a 15-second deadline;
normal idle time does not start that deadline. `: keepalive` comment frames are
sent every five seconds during idle periods and contain no business event,
sequence, cursor, credential, or payload.

The connection writer uses a bounded channel of 256 frames. A slow client
applies backpressure instead of growing memory without limit. Dropping the
client closes the writer; shutdown also stops it. The SSE logs proxy location
uses `proxy_buffering off` and a 60-second read timeout, which is compatible
with the five-second keepalive and does not change the logs/targets allowlist.

`scripts/deploy/check-streaming.sh sse` checks these bounds and runs reorder,
overflow, gap-timeout, and keepalive tests. The `prd08_live_keepalive`
integration test verifies the real five-second comment frame through the public
SSE endpoint without producing a business event or changing sequence/cursor.

## Gap failure and disconnect cleanup

A known sequence gap times out after 15 seconds, a full 256-event reorder
buffer fails closed, and broadcast lag emits the same unavailable frame. Each
failure ends the stream without adding a second error schema or any secret or
payload. The writer also watches `sender.closed()`, so a dropped client wakes
and stops the producer even while it is waiting for the next event. Slow-client
and immediate-disconnect paths therefore release the upstream task and keep the
remaining memory bounded.

`scripts/deploy/check-streaming.sh failure` covers gap timeout, full-buffer,
lagged, immediate-disconnect, and slow-client cleanup. The
`prd55_disconnect_recovery` integration test closes a real SSE client, opens a
new connection, and verifies that the next keepalive arrives normally without a
business event or leaked task.

## Worker backpressure and saturation

Each worker WebSocket has an outbound channel capped at 256 task messages. The
dispatcher reserves a slot before reading or claiming a lease. A full or closed
channel is rejected immediately and signals the connection loop to disconnect,
so saturation cannot claim another lease or grow a slow client's memory without
limit. Task creation and the existing message and lease contracts are unchanged.

`scripts/deploy/check-streaming.sh saturation` rejects unbounded channel
primitives and runs the 256-message, repeated-overflow unit test. The
`prd22_slow_client_disconnects_at_bounded_saturation` integration test pauses a
real WebSocket after its handshake, fills the outbound queue, verifies bounded
disconnection and that the unsent attempt stays pending, then releases the
transport and observes closure.

## Worker protocol heartbeat and timeout

An idle worker connection sends an empty WebSocket protocol Ping every five
seconds. A matching Pong clears the pending timeout; a missing Pong closes the
connection after ten seconds. Protocol Ping/Pong does not call the business
`WsMessage::Heartbeat` path and does not update the session heartbeat or lease.
Client disconnect follows the same bounded upstream cleanup without renewing a
lease. The worker proxy read timeout is 60 seconds, longer than the protocol
heartbeat and timeout periods.

`scripts/deploy/check-streaming.sh heartbeat` checks these mechanisms and runs
`prd56_protocol_heartbeat_and_timeout` against real WebSocket clients. The test
covers Pong keepalive without a business heartbeat, unchanged lease state and
expiry across disconnect and Pong timeout, and bounded upstream cleanup.

A closed worker connection is removed from dispatch before its database session
is marked disconnected. If that update fails, its session ID remains pending;
a later registration for the same worker retries cleanup before registration.
A live connection continues to reject duplicate registrations. Session cleanup
never changes the worker's lease. A transaction-scoped PostgreSQL advisory lock
serializes registration and cleanup for the same worker even when a client-side
commit timeout leaves the database outcome pending. Hash collisions can cause
unrelated workers to contend; each lock wait and database operation is bounded
to two seconds, so contention or a database failure can return `unavailable`.

The in-process registry admits new registrations while fewer than 4,096 entries
are in flight or awaiting cleanup; it does not impose a limit on live workers.
Existing live workers can become pending even above that threshold, so their
cleanup state is retained. At the threshold, each registration attempts to
reclaim at most one pending entry before reserving a slot. A busy entry or a
database failure can prevent reclamation, and registrations can retry. Active
entries are never reclaimed.
This recovery relies on the production server's existing single-instance lock
and startup session fencing; it does not treat an unknown database session as a
failed local connection.

## Built-in health check

`orion-server health-check` reads only the non-secret `ORION_LISTEN` value and
makes one direct request to loopback `/v1/health`; `health-check --ready` uses
`/v1/ready` instead. Neither form loads database, S3, or JWT secrets or invokes
curl, wget, or another helper process. Connect, write, and read operations each
have a two-second timeout. An HTTP 200 response exits zero without output.
Invalid addresses, connection failures, timeouts, and non-200 responses exit
non-zero with only `health check failed`, without credentials, connection
strings, or private addresses. All other subcommands or extra arguments are
rejected with a fixed usage message.

`/v1/health` is only process liveness. `/v1/ready` is accepted only from a
loopback peer and returns the `ReadyResponse` DTO: 200 with `ready`, or 503
with `unavailable`. Startup is marked ready only after migration, object-store
preflight, and listener binding succeed. Each request then runs a two-second
bounded `SELECT 1` and sentinel HeadObject probe. A failed startup cache,
database, or sentinel fails closed without exposing dependency details. These
probes do not rerun migration, write business data, or write objects.

The proxy does not forward `/v1/ready` and returns 404. The default
`proxy-smoke.sh` run verifies the internal ready check and that proxy rejection
before the existing forwarding checks.

## Runtime dependency failure and janitor backoff

A temporary database-pool or S3 failure makes `/v1/ready` return 503 while
`/v1/health` remains 200. Once the dependency responds normally, readiness
returns 200 without a process restart. These failures do not use the dedicated
advisory-lock loss path.

The janitor limits each tick to two seconds. A failed or timed-out tick backs
off from 100ms exponentially up to five seconds; a successful tick resets the
backoff. The existing task is retained rather than creating a task per failure.
Invalid pool configuration still fails before listener binding. Loss of the
dedicated lock connection closes the listener and exits non-zero within the
existing bounded shutdown path.

## Structured request logs and rotation

Every HTTP request emits one JSON object with `request_id`, `route`, `status`,
`duration_ms`, and `dependency_kind`. `route` is the Axum matched-path template,
not a raw URL. `dependency_kind` is one of `none`, `readiness`, `object_store`,
or `database`. A missing or invalid request ID becomes `unavailable`; valid
request IDs retain the same bounded identifier used by the API. Headers,
authorization values, query strings, request or response bodies, connection
strings, and dependency addresses are never logged.

`deploy/compose.yaml` includes `deploy/logging.yaml` unconditionally. The
merged configuration applies the Docker `local` driver to all nine services,
with `max-size=20m` and `max-file=5`. These files use Docker's binary local-log
format and compressed rotation; operators use `docker logs` rather than
assuming plain-text JSON storage.

`python3 scripts/deploy/check-observability.py logs` validates the merged
configuration and writes a bounded structured sample through the real local
driver. It verifies a current and compressed rotated file, size bounds, gzip
integrity, a readable sample, and removal of older records. The Rust
`prd10_structured_logs_are_bounded_and_redacted` test parses the actual server
stderr JSON and checks that authorization, secrets, addresses, and payloads are
absent.

## External signals and listener scope

The `blackbox` service uses a pinned `prom/blackbox-exporter:v0.27.0` image and
listens only on `127.0.0.1:9115`. Its `http_loopback_ready` module probes only
`http://127.0.0.1:8080/v1/ready` with a two-second timeout and accepts only
HTTP 200 without following redirects. It is not a public proxy endpoint.

`orion-monitor.service` runs `monitor.sh run` with a 64MiB memory limit. Docker
start/die/restart events, shutdown deadlines, and readiness dependency changes
are reduced to fixed service/status fields. Signals do not include container
IDs, tokens, private addresses, payload, or signed URLs. The monitor writes at
most 64 records atomically to `monitor-signals.jsonl` through
`${ORION_OPS_ROOT}/current`; complete `.prom` snapshots are published separately
and scraping is a separate responsibility.

`monitor.sh check-listeners` runs `ss -H -ltnp` only for stack container PIDs
and their descendants, and requires their listeners to be loopback. Other host
processes are outside its inspection scope. `monitor-smoke.sh signals` verifies
real blackbox success/failure, container exit/restart, a forced shutdown
deadline, dependency changes, bounded intermediate files, and exclusion of an
unrelated listener.

The signal directory is `root:65534/0750`; temporary and final files are
`root:65534/0640`. Only root can write, while the 65534 group has read-only
access. `monitor-smoke.sh textfile` uses a root fixture runner to create the
files, verifies owner and mode with `stat`, and then reads the final file as
`65534:65534`.

`monitor.sh publish` validates every signal record before publication. It writes
`.orion-monitor.prom.tmp`, which is hidden and does not end in `.prom`, and
removes it after success or failure. A valid snapshot is atomically renamed to
`orion-monitor.prom`; invalid records never replace the previous complete file.
`monitor-smoke.sh publish` exercises concurrent readers, rejected publication,
unchanged content, ACLs, and temporary-file cleanup.

The `node-exporter` service uses the pinned `prom/node-exporter:v1.10.2` image
at `sha256:3ac34ce007accad95afed72149e0d2b927b7e42fd1c866149b945b84737c62c3`.
It runs as `65534:65534`, disables default collectors, and enables only the
textfile collector. `${ORION_OPS_ROOT}/current` is mounted read-only at
`/var/lib/orion2/monitor`; its only listener is `127.0.0.1:9100` on the host
network. `monitor-smoke.sh node` checks the actual identity, mount, exported
snapshot, collector set, and listener set for the container's PID tree.

The `prometheus` service uses the pinned `prom/prometheus:v3.7.3` image at
`sha256:49214755b6153f90a597adcbff0252cc61069f8ab69ce8411285cd4a560e8038`.
It listens only on `127.0.0.1:9090`, retains samples for seven days and at most
1GiB, and stores its TSDB in the `prometheusdata` volume. Its read-only
configuration scrapes the blackbox `/probe` endpoint for loopback readiness and
the node-exporter textfile endpoint, with a five-second interval and
three-second timeout. `monitor-smoke.sh stack` checks both targets and their
metrics, queries the actual retention flags, and verifies each stack
container's listener set.

`deploy/alerts.yaml` defines database and object-store outage alerts, container
startup failure, and restart exhaustion. The node-exporter scrape normalizes
`dependency_kind=database` to `db` and `object_store` to `s3`, so those rules use
stable `db` and `s3` labels. `Orion Readiness Failure` uses a continuous
one-minute `probe_success == 0` condition and recovers when the probe returns to
one. `Orion Shutdown Deadline` uses the monitor's deadline signal and recovers
after five quiet minutes. Every rule has a critical severity, a one-minute
pending period, and an explicit recovery window. The file is mounted read-only
at `/etc/prometheus/alerts.yaml`. `alert-smoke.sh definitions` validates the
configuration and uses `promtool test rules` to evaluate all six alert cases.
`alert-smoke.sh trigger` independently evaluates the database, object-store,
startup/restart, readiness, and shutdown scenarios. Each scenario must produce
the expected firing alerts and prints its own success result; skipped scenarios
do not count, and no recovery or notification assertion is included.
`alert-smoke.sh recover` evaluates finite failure timelines followed by healthy
or quiet windows for the same five scenarios. It requires the corresponding
alerts to be absent after each recovery window and prints one success result per
scenario, without notification assertions or a permanent-failure fixture.

The `alertmanager` service uses the pinned `prom/alertmanager:v0.28.1` image at
`sha256:27c475db5fb156cab31d5c18a4251ac7ed567746a2483ff264516437a39b15ba`.
It listens only on `127.0.0.1:9093`, with an empty cluster listen address so no
9094 listener is opened. The read-only template contains no webhook secret;
startup reads the protected `ORION_ALERT_WEBHOOK_URL_FILE` directly in the
renderer, without copying the secret into a command-line argument, and writes a
root-restricted configuration in `/tmp` before starting Alertmanager. Prometheus sends alerts to `127.0.0.1:9093`. Webhook
payloads contain only alert names, severity, status, recovery metadata and the
bounded scrape job and loopback instance labels, and `send_resolved` is enabled. `alert-smoke.sh notify` verifies actual firing and
resolved delivery, payload labels, and the Alertmanager PID listener set.

## Storage bootstrap and preflight

`scripts/deploy/bootstrap-storage.sh` runs with POSIX `/bin/sh`, `jq`, and
`timeout` inside the pinned `rustfs/rc:v0.1.36` client image at digest
`sha256:ab024bfebee49a750ce886b4c70963ccd9ddaa03f491704a90710641d7a26699`.
It reads `ORION_STORAGE_ADMIN_ACCESS_KEY_FILE`,
`ORION_STORAGE_ADMIN_SECRET_KEY_FILE`, `ORION_STORAGE_SERVER_ACCESS_KEY_FILE`,
and `ORION_STORAGE_SERVER_SECRET_KEY_FILE`. Direct secret environment variables
are rejected. `ORION_STORAGE_BUCKET` and `ORION_STORAGE_POLICY_NAME` select the
private bucket and policy; `ORION_STORAGE_ENDPOINT` defaults to
`http://rustfs:9000`, and `ORION_STORAGE_RC` defaults to `/usr/bin/rc`.
Management commands have a 30-second bound and use a temporary home and policy
and lifecycle files, all removed on exit.

Bootstrap is idempotent. It creates the bucket if needed, sets anonymous access
to private, creates the server identity and policy, and writes the sentinel.
It also installs exactly one lifecycle rule, `orion2-preflight-expiry`, which
expires objects after one day and matches only `.preflight/`; business log
prefixes are not included. The server identity and secret must differ from the
admin identity and secret; reusing them fails before any management call. The
server can get, put, and delete only `environment/*`, `.preflight/*`, and the
exact sentinel. ListBucket is restricted to those prefixes. It cannot create
buckets, change IAM policy, perform admin operations, or write other prefixes.
There is no fallback to the admin identity. Anonymous PUT, LIST, and GET are
rejected.

The server probes only the sentinel after migration and before listener bind.
A missing sentinel returns `not_found` through the object-store API and prevents
startup. Memory, S3, and retry adapters preserve `not_found` and `http 403`
authorization semantics; HeadObject operations have a bounded timeout and do
not retry deterministic authorization errors.

When using the native GCS backend (`GcsStore`, backed by `object_store` with
inner retries disabled and bounded `ClientOptions` timeouts strictly below
`PUT_TIMEOUT_MS`), error mapping and retry semantics are:

- `get` and `head_object` `404` map to `not_found`; `delete` `404` succeeds
  idempotently. `get` enforces a bounded 1 MiB read cap (`GCS_MAX_GET_BYTES`) on
  declared length and streamed chunks, rejecting oversized objects as
  `invalid_request` (non-retryable) without unbounded buffering; responses
  omitting `Content-Length` fail closed at header parsing as non-retryable
  `unavailable`.
- `5xx` responses (including transient `5xx` from the metadata/OAuth token
  endpoint) map to `unavailable` with message `http {status}`, and
  request/connect/read timeouts map to `unavailable` with
  `object store operation timed out`; both are retried exclusively by the outer
  `RetryingStore`.
- `401` and `403` authentication/authorization failures fail closed as
  `unavailable` with message `http 401` or `http 403`, and non-`5xx`
  credential-provider failures (such as metadata `404`, OAuth `400`, or
  malformed ADC files) map to `unavailable` with message
  `gcs credential request failed`; none of these are retried.
  Unlike S3 (which preserves `invalid_request` / `http 403`), GCS intentionally
  surfaces `401`/`403` as `unavailable` so staging/production alerting catches
  Workload Identity or IAM failures. Error envelopes and `Debug` output never
  include credentials, response bodies, or object contents.

After the sentinel succeeds, startup writes one small `.preflight/<boot-id>`
object with a unique ID for that process, reads it back, and compares the exact
body. Success deletes the object. Readback mismatch and failed writes also make
a bounded best-effort cleanup attempt limited to the expected preflight body;
an existing different object is not overwritten or deleted. Roundtrip failure
prevents listener bind and exits non-zero. The lifecycle rule is only a
fallback for per-boot residue, not a substitute for this cleanup.

`ORION_MIGRATION_TIMEOUT_SECONDS` defaults to 60 and accepts 1–60 seconds. The
bounded override supports deterministic timeout tests; production uses the
60-second default. `STARTUP_TIMEOUT_DEFAULT` is 90 seconds and covers lock
acquisition, state initialization, migration, storage preflight, and listener
bind, not the running service. Startup SIGTERM/SIGINT cancels the current lock
wait, migration, or preflight step, exits non-zero without binding, and releases
the advisory-lock connection. Roundtrip cancellation cleanup is also bounded by
the configured shutdown deadline. Startup cancellation diagnostics contain only
a stage name and never credentials. Startup handlers are removed once startup
completes and replaced by a service-phase SIGTERM/SIGINT handler. Service
cancellation uses the same shared shutdown state as the lock watchdog.

`ORION_SHUTDOWN_TIMEOUT_SECONDS` defaults to 30 and accepts 1–30 seconds. A
shared `Shutdown` value is cloned into the service, janitor, and every WS/SSE
session. Calling `cancel()` is idempotent: the listener stops accepting, live
connections and background tasks end, the advisory-lock connection is released,
and the DB pool closes within this bounded deadline. A close future that does
not finish by the deadline returns `database pool close timed out`, which the
process propagates as a non-zero exit. Deployment stop grace must exceed this
deadline. Existing `serve(listener, state)` and `AppState::connect` signatures
are unchanged, and cancellation diagnostics never contain credentials or
payloads.

During shutdown the janitor does not process newly expired leases and the
advisory-lock connection is released. A lease whose deadline passes during the
stop remains unprocessed. On restart the process reacquires the lock before
fencing old sessions, then replays only unexpired leases with their original
lease and attempt IDs. Expired leases are not replayed and no additional lease
rows are created.

Required variables, without values or credentials in diagnostics:

Common variables (all object-store modes):

- `ORION_LISTEN` (loopback host and a non-zero port)
- `ORION_JWT_ISSUER`
- `ORION_JWT_AUDIENCE`
- `ORION_JWT_CURRENT_KEY_ID`
- `ORION_DATABASE_URL_FILE`
- `ORION_JWT_HMAC_SECRET_FILE` (the HMAC must contain at least 32 bytes)

Backend selection via `ORION_OBJECT_STORE`:

- Default (`ORION_OBJECT_STORE` unset or `ORION_OBJECT_STORE=s3`):
  - Requires `ORION_S3_ENDPOINT`, `ORION_S3_BUCKET`,
    `ORION_S3_ACCESS_KEY_ID_FILE`, and `ORION_S3_SECRET_ACCESS_KEY_FILE`.
  - Rejects `ORION_GCS_BUCKET`.
- Native GCS (`ORION_OBJECT_STORE=gcs`):
  - Requires `ORION_GCS_BUCKET`.
  - Rejects all 14 S3 configuration variables in closure-based loaders
    (`ORION_S3_ENDPOINT`, `ORION_S3_ENDPOINT_FILE`, `ORION_S3_BUCKET`,
    `ORION_S3_BUCKET_FILE`, `ORION_S3_ACCESS_KEY_ID`,
    `ORION_S3_ACCESS_KEY_ID_FILE`, `ORION_S3_SECRET_ACCESS_KEY`,
    `ORION_S3_SECRET_ACCESS_KEY_FILE`, `ORION_S3_REGION`,
    `ORION_S3_REGION_FILE`, `ORION_S3_FORCE_PATH_STYLE`, `ORION_S3_PREFIX`,
    `ORION_S3_SESSION_TOKEN`, `ORION_S3_SESSION_TOKEN_FILE`) without reading S3
    secret files; process entrypoints (`main`, `load_config_from_process_env`,
    `boot_from_process_env`) additionally reject every `ORION_S3_*`, `GOOGLE_*`,
    and `GCE_METADATA_*` prefix in `std::env::vars_os()` (including non-UTF-8
    Unix names).
  - Rejects `GOOGLE_APPLICATION_CREDENTIALS`, `GOOGLE_SERVICE_ACCOUNT`,
    `GOOGLE_SERVICE_ACCOUNT_PATH`, `GOOGLE_SERVICE_ACCOUNT_KEY`,
    `GOOGLE_BUCKET`, `GOOGLE_BUCKET_NAME`, `GOOGLE_BASE_URL`,
    `GOOGLE_BEARER_TOKEN`, `GOOGLE_SKIP_SIGNATURE`, `GCE_METADATA_HOST`,
    `GCE_METADATA_ROOT`, and `GCE_METADATA_IP`.
  - Any unknown `ORION_OBJECT_STORE` value fails closed before socket bind;
    configuration diagnostics name only the rejected variable and never print
    its value.

GCS credential modes and precedence (ADR-GCS-05):

1. Well-known local ADC file
   (`$HOME/.config/gcloud/application_default_credentials.json`, types
   `service_account` or `authorized_user` only): used if present (for example
   local `gcs_contract` runs after `gcloud auth application-default login`), and
   takes precedence over the metadata server.
2. GKE Workload Identity (GCE metadata server): used when the well-known ADC
   file is absent; this is the default path for staging/production KSA `orion2`.
3. Explicit `GOOGLE_APPLICATION_CREDENTIALS`, service-account JSON key files or
   inline keys, `GOOGLE_*` builder overrides, and `GCE_METADATA_*` endpoint
   redirects are unsupported and rejected during configuration loading.
   External-account federation ADC files in `$HOME/.config/gcloud/` are
   unsupported and rejected during GCS store initialization (`GcsStore::new`)
   before socket bind.

The secret files each contain one value with an optional final newline.
Missing, empty, unreadable, or internally multiline files are rejected. Direct
`ORION_DATABASE_URL`, `ORION_JWT_HMAC_SECRET`, `ORION_S3_ACCESS_KEY_ID`, and
`ORION_S3_SECRET_ACCESS_KEY` environment variables are rejected by the
production entrypoint instead of being used as a fallback. Secret contents and
file paths do not appear in error diagnostics. `load_config_with_secret_files`
is the additive entrypoint used by `main` and `boot_from_process_env`.

`ORION_DB_MAX_CONNECTIONS` defaults to 10 and accepts 2 through 50.
`orion_db::connect` and `AppState::connect` preserve that default for existing
callers. The additive `connect_with_max_connections` APIs and `from_config`
apply the configured pool limit without consuming a connection from the
independent advisory-lock session. No request path creates a new pool.

`AppState::from_config` delegates object-store construction to the database-free
`build_log_store` factory, wrapping `AwsS3Store` or `GcsStore` inside
`RetryingStore<Arc<dyn ObjectStore>>`. `production_snapshot().object_store`
reports `"AwsS3"`, `"Gcs"`, or `"unavailable"` accordingly without exposing
credentials. `AppState::with_log_store(AwsS3Config)` remains unchanged as the
S3-compatible entrypoint, and `deploy/compose.yaml` keeps S3 as the default
deployment backend.

`deploy/orion-server.env.example` contains only non-sensitive environment
variables and secret file paths; it does not use shell eval. Validate it and
the additive configuration tests with `python3 scripts/deploy/check-config.py`.
The test runners delete their run-specific secret files on both successful and
failed runs. `ORION_TEST_JWT_HMAC_SECRET` belongs to the test infrastructure
only.

### Isolated container-bridge test opt-in (`ORION_ALLOW_CONTAINER_BRIDGE=1`)

By default (when `ORION_ALLOW_CONTAINER_BRIDGE` is unset or set to any value
other than `1`), `orion-server` and `orion-server health-check [--ready]`
enforce strict `127.0.0.1:<nonzero-port>` loopback validation, and
`orion-logs`'s `AwsS3Store` preserves its existing `http://127.0.0.1:<u16>`
loopback validation. `deploy/compose.yaml` and
`deploy/orion-server.env.example` keep this default unchanged.

Setting `ORION_ALLOW_CONTAINER_BRIDGE=1` is an explicit opt-in **exclusively
for isolated Docker Compose bridge test networks** (such as
`deploy/compose.worker.yaml` and `deploy/compose.fullstack-debug.yaml`, never
for public or production host exposure). When set to `1`:

- `ServerConfig` additionally permits `ORION_LISTEN=0.0.0.0:<nonzero-port>`
  while still rejecting port `0` and arbitrary non-loopback addresses.
- `orion-server health-check` and `orion-server health-check --ready` map
  `0.0.0.0:<port>` to `127.0.0.1:<port>` so `/v1/ready` continues to accept only
  in-container loopback peers.
- `AwsS3Store` additionally permits `http://<rfc1123-hostname>:<nonzero-port>`
  for same-network service names (e.g., `http://rustfs:9000`), while strictly
  rejecting userinfo, paths, queries, fragments, port `0`, non-loopback IPv4
  literals (including decimal, octal, and hexadecimal numeric forms) and IPv6
  literals, and illegal characters.

### JWT trust and token issuance

The secret-file production entrypoint requires explicit `ORION_JWT_ISSUER` and
`ORION_JWT_AUDIENCE` values and rejects the test issuer. `OwnedJwtPolicy`
carries those owned values into HTTP, WS, and SSE authorization while retaining
the existing scope sets and 900-second maximum TTL. The static policies and
`JwtClaims::validate` remain compatible for existing test callers;
`AppState::connect` keeps that static behavior. Staging and production must use
different issuer, audience, HMAC, database, bucket, and listen configuration;
none of those values is inherited across trust domains.

`scripts/deploy/issue-token.py` uses only the Python standard library. It reads
an owner-only HMAC file and issues `task.write`, `task.read`, `log.read`, or
`runner.connect` tokens with a TTL of 1–900 seconds. It rejects the test issuer,
invalid IDs, and other scopes. Tokens are written only to an owner-only regular
file supplied as a protected descriptor, never to a terminal or diagnostic
stream. For example, with non-secret arguments and a previously protected HMAC
file:

```bash
umask 077
python3 scripts/deploy/issue-token.py \
  --secret-file /run/secrets/orion_jwt_hmac_secret \
  --issuer https://orion2.internal/issuer \
  --audience orion.v1.server \
  --subject service01 --environment-id env01 --scope task.read \
  --ttl-seconds 60 --output-fd 3 3>/run/orion2/client-token
```

Run `python3 scripts/deploy/check-jwt.py` to verify signing, protected output,
TTL and scope rejection, and owned-policy compatibility. The server rejects an
incorrect HMAC, issuer, audience, or scope and expired tokens with HTTP 401.

### JWT key ring rotation

`ORION_JWT_CURRENT_KEY_ID` identifies the HMAC in
`ORION_JWT_HMAC_SECRET_FILE`; that file remains the current secret. During the
overlap window, also configure `ORION_JWT_PREVIOUS_KEY_ID` and
`ORION_JWT_PREVIOUS_HMAC_SECRET_FILE` as a pair. The previous ID must differ
from current and its protected file must contain at least 32 bytes. A direct
previous-secret environment variable, an unpaired setting, or an invalid file
prevents startup. Startup loads current first and previous second.

Pass `--key-id` to `issue-token.py` to put the selected ID in the JWT header.
The server accepts current and previous IDs only while both are configured. An
unknown ID is rejected; a token without an ID continues to use the current HMAC
for compatibility. End the overlap by stopping the server, removing both
previous settings, and restarting. The previous ID is then unknown and its
token is rejected while current continues to work. Key IDs and secrets are
never written together to diagnostics, and the key-ring `Debug` view redacts
both secrets. Run `python3 scripts/deploy/check-jwt.py rotation` and the
`prd52_` integration scenario to verify both sides of the overlap window.

### Database and storage credential rotation

The server reads its secret files during process startup; it does not hot-reload
them. Use two login roles for a PostgreSQL rotation and two storage identities
for an S3 rotation. Give the new role or identity the same narrowly scoped
permissions as the old one, then verify that both old and new credentials work
before stopping the server. This is the configured overlap window.

Stop the server, replace the protected secret files with the new database URL
and storage credentials, and start it again. Verify health and new connections
with the new identities before ending the overlap window. Revoke login on the
old database role and remove the old storage identity only after that check;
subsequent attempts to use either old identity must fail. Before revocation, a
rollback restores the old secret files and restarts the server. Rotation and
rollback commands must not print secret-file contents or connection URLs.
Validate the restart-only loading contract with
`python3 scripts/deploy/check-config.py rotation`; the `prd51_` integration
scenario exercises the real old/new windows and revocation.

## Focused integration runner

Export a unique `RUN_ID`, then pass the test command to
`scripts/test-infra/with-run.sh`. The runner starts and checks the existing
`orion2-<RUN_ID>` PostgreSQL/RustFS Compose project in a separate subprocess,
runs the requested command in another bounded subprocess, and always tears down
and asserts cleanup on exit. It uses `.env.test.example` only when `.env.test`
is absent. The command timeout defaults to 1800 seconds and can be restricted
with `ORION_TEST_WITH_RUN_TIMEOUT` (1–3600 seconds).

```bash
export RUN_ID="prd-01-$(date -u +%Y%m%dt%H%M%Sz)"
scripts/test-infra/with-run.sh cargo test -p orion-server \
  --test production_bootstrap -- --ignored --test-threads=1 prd01_
```

`production_bootstrap` tests run Cargo's same-package
`CARGO_BIN_EXE_orion-server` binary, including a custom `CARGO_TARGET_DIR`.
`ORION_SERVER_BIN` can override that path with another explicitly built binary;
the tests never use another crate's `CARGO_BIN_EXE_*` variable. Tests stop only
the child processes they create. Run the focused command twice with different
`RUN_ID` values to verify that neither run leaves Compose resources, endpoint
manifests, or the run-specific manifest directory behind. The CI integration
profile additionally checks cleanup after a deliberately failing command.
Tests that migrate or reset the shared per-run database hold the target-wide
`PROCESS_DB_LOCK`, so the complete integration target is also safe under
Cargo's default parallel test threads; focused `--test-threads=1` is not used
to hide fixture races.

## TTL-stop client recovery

A client that loses the server during a long task must stop reconnecting after
its configured bound; a stopped server must not be reported as a completed task.
After the full 60-second lease TTL has elapsed, restart the same database and
bucket namespace and allow a fresh authenticated WS connection. Startup marks
stale sessions disconnected and the janitor expires the old lease before any
eligible work is reclaimed. A completion carrying the old lease is rejected as
`stale_lease` and cannot set the attempt to succeeded or set its completion
time. This is separate from the unexpired replay and lock-fencing scenarios.

The `prd74_` integration test performs the real stop, waits beyond the TTL,
connects again and verifies that an old completion is rejected without changing
the unfinished attempt:

```bash
export RUN_ID="prd-74-$(date -u +%Y%m%dt%H%M%Sz)"
scripts/test-infra/with-run.sh cargo test -p orion-server \
  --test production_bootstrap -- --ignored --test-threads=1 prd74_
```

The staging recovery smoke additionally starts the real TLS client, stops the
server, requires the client's bounded reconnect failure, restarts after the TTL
and verifies a fresh connection with no forged completion. Build the explicit
server binary first, then run:

```bash
export RUN_ID="prd-74-worker-$(date -u +%Y%m%dt%H%M%Sz)"
cargo build -p orion-server --bin orion-server
export ORION_SERVER_BIN="${PWD}/target/debug/orion-server"
scripts/test-infra/with-run.sh scripts/deploy/staging-worker-smoke.sh recovery
```

These checks preserve the old attempt and do not change lease TTL, backup
silencing, or production caller state.

## Task cancellation and WS Cancel delivery

`POST /v1/tasks/{task_id}/cancel` requires a valid `task.write` JWT and
`X-Request-Id` header, and is exposed through the existing nginx allowlist
(`location ^~ /v1/tasks/`).

The handler calls `orion_db::OrionDb::cancel_task` as its unique linearization
point:

- Missing or cross-environment tasks return `404 not_found`.
- Already-terminal tasks (`succeeded`, `failed`, `cancelled`) return
  `409 conflict` without writing lifecycle or audit events.
- Active (`accepted` or `running`) tasks commit `tasks.status = 'cancelled'`,
  `build_attempts.status = 'cancelled'`, and release any active lease before
  returning `200 TaskCancelResponse { status: "cancelled" }`.

Only after the database transaction commits does the server attempt a
non-blocking / bounded-timeout (`50ms` overall bound covering registry lookup,
per-worker dispatch serialization, and outbound enqueue) best-effort
`WsMessage::Cancel` push carrying the revoked `lease_id` to the worker's active
WebSocket outbound channel. Because both `try_dispatch` (which re-verifies the
active lease before enqueueing `WsMessage::Task`) and `try_send_cancel`
serialize on the worker's per-connection dispatch lock, a revoked `WsMessage::Task`
is never enqueued after its `WsMessage::Cancel`. If the worker is disconnected,
reconnecting, or its bounded outbound channel (`256` frames) is saturated, the
server writes a non-panicking redacted structured warning
(`cancel.ws_delivery_skipped`) to stderr and still returns `200 OK`; the
cancelled task is never redispatched when the worker reconnects. Any subsequent
worker `output`, `target_status`, or `complete` frame carrying the revoked
`lease_id` is rejected with plaintext `stale_lease` and cannot overwrite
`cancelled`.

## Outbound Mega2 CI callback outbox dispatcher

When `ORION_MEGA2_CALLBACK_BASE_URL` is configured, `orion-server` runs an optional
background dispatcher tied to its shared shutdown token that drains `ci_callback_outbox`
rows to `PUT {base}/api/v1/cl/{link}/checks/ci`.

- **Configuration and startup invariants:**
  - `ORION_MEGA2_CALLBACK_BASE_URL`: pathless origin (`scheme://host[:port]`, rejecting
    path prefixes, userinfo, query, or fragment) using HTTPS or loopback HTTP
    (`127.0.0.1`/`localhost`/`[::1]`); container-bridge HTTP (such as `http://mega2:8000`)
    requires explicit `ORION_ALLOW_CONTAINER_BRIDGE=1`.
  - `ORION_MEGA2_CALLBACK_SECRET` (or `ORION_MEGA2_CALLBACK_SECRET_FILE` in secret-file mode,
    where direct env is forbidden): required whenever `ORION_MEGA2_CALLBACK_BASE_URL` is set,
    minimum `32` bytes, redacted from `Debug` and logs.
  - `ORION_MEGA2_DETAILS_URL_BASE`: optional clean `http(s)` base URL for `details_url`.
  - `ORION_MEGA2_CALLBACK_TIMEOUT_SECS`: `2..=15` seconds (default `10`).
  - `ORION_MEGA2_OUTBOX_LEASE_SECS`: default `45`; startup fails closed unless
    `ORION_MEGA2_OUTBOX_LEASE_SECS >= ORION_MEGA2_CALLBACK_TIMEOUT_SECS + 30` (max `3600`).
  - `ORION_MEGA2_OUTBOX_MAX_IN_FLIGHT`: `1..=16` (default `8`).
- **Signing, bounded concurrency, and `lease_epoch` fencing:**
  - Each poll round claims at most `max_in_flight` due rows (atomically incrementing
    `lease_epoch`) and dispatches them concurrently in a bounded `JoinSet` using a
    `Policy::none()` (no redirects) HTTP client.
  - Before the first HTTP attempt, the serialized JSON body is atomically frozen into
    `ci_callback_outbox.payload_json` (schema v5, `COALESCE`) under the active `lease_epoch`.
    Every delivery attempt computes a fresh Unix timestamp (`X-Orion-Timestamp`) and
    recomputes `X-Orion-Signature-V2` over `"orion-mega-v2\nPUT\n/api/v1/cl/{link}/checks/ci\n{ts}\n{nonce}\n\n{body_sha256}"`
    while keeping `X-Orion-Nonce` and the frozen JSON body byte-identical across retries,
    restarts, and `ORION_MEGA2_DETAILS_URL_BASE` changes.
  - `2xx` and contract-recognized permanent rejections (`409` with `code` in
    `stale_head_revision | cl_not_open | stale_commit | already_terminal | nonce_conflict`,
    and `404` with `code == cl_not_found`) finalize the row via `lease_epoch`-fenced
    `mark_ci_callback_delivered` (emitting a redacted structured stderr event for permanent
    stops). Unrecognized `404`/`409` responses (such as proxy 404s) and retryable errors
    (`5xx`, `429`, transport/timeout) apply `lease_epoch`-fenced exponential backoff
    (`2s..=60s`) and move to `dead_letter` after `20` attempts. A stale lease holder
    cannot overwrite a newer holder's row (0 rows affected).
- **Wakeup and shutdown:** Task submit, retry, cancel, webhook creation, worker lease ack,
  attempt completion, and finalized lease expiration wake the dispatcher via `Notify`. On
  server shutdown, the dispatcher stops cleanly before the PostgreSQL pool is closed.
