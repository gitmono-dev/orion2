# orion-server

The production `orion-server` binary loads all seven required variables before
binding. It creates one `AppState`, with the same PostgreSQL pool and HMAC used
by the HTTP/WS/SSE handlers and an `AwsS3` log store, then serves the existing
`/v1` routes. `/v1/health` is available only after the configured orion2
PostgreSQL database finishes its forward-only migrations. A migration failure
or timeout prevents listener creation and exits non-zero without deleting
business data. Migrations retain sqlx's per-migration transaction semantics;
there is no down migration and no access to Mega databases. Storage preflight
and operating-system signal handling are separate rollout stages; this
entrypoint is not yet a complete production deployment.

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

`ORION_MIGRATION_TIMEOUT_SECONDS` defaults to 60 and accepts 1–60 seconds. The
bounded override supports deterministic timeout tests; production uses the
60-second default. The overall 90-second startup budget and startup signal
handling are implemented separately.

`ORION_SHUTDOWN_TIMEOUT_SECONDS` defaults to 30 and accepts 1–30 seconds. A
shared `Shutdown` value is cloned into the service, janitor, and every WS/SSE
session. Calling `cancel()` is idempotent: the listener stops accepting, live
connections and background tasks end, and the DB pool closes within this
bounded deadline. The same cancellation entrypoint is used by the advisory
lock watchdog and will be reused by OS signal handling. Existing
`serve(listener, state)` and `AppState::connect` signatures are unchanged, and
cancellation diagnostics never contain credentials or payloads.

Required variables, without values or credentials in diagnostics:

- `ORION_LISTEN` (loopback host and a non-zero port)
- `ORION_DATABASE_URL`
- `ORION_JWT_HMAC_SECRET` (at least 32 bytes)
- `ORION_S3_ENDPOINT`
- `ORION_S3_BUCKET`
- `ORION_S3_ACCESS_KEY_ID`
- `ORION_S3_SECRET_ACCESS_KEY`

`ORION_TEST_JWT_HMAC_SECRET` belongs to the test infrastructure only.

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
