# orion-server

The production `orion-server` binary loads all seven required variables before
binding. It creates one `AppState`, with the same PostgreSQL pool and HMAC used
by the HTTP/WS/SSE handlers and an `AwsS3` log store, then serves the existing
`/v1` routes. `/v1/health` is available after startup. Database migration,
cross-process locking, storage preflight, and operating-system signal handling
are separate rollout stages; this entrypoint is not yet a complete production
deployment.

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
