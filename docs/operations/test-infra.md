# Test infrastructure (PT01-03)

PostgreSQL and RustFS are started only with Compose profile `integration`.
Commands require a non-empty lowercase `RUN_ID` (`[a-z0-9][a-z0-9-]*`, no dots or
underscores) and map it to the Compose project,
ownership labels, database name, bucket `orion2-<RUN_ID>`, and object
prefix `run/<RUN_ID>`. Credentials stay in repository-root `.env.test`
(copy `.env.test.example`) and are injected only with Compose `--env-file`;
scripts never `source` that file into the host shell. There is no fallback
to shared databases or local files.

## Images

Pinned in `docker-compose.test.yml`:

- `postgres:15-alpine@sha256:fe0737ba566a2c5b2a28f34433c0a423261900ec17b9bf7ad115e1aae7e57f1b`
- `rustfs/rustfs@sha256:84ce557a0245a06a9aae5516f55ee0f007fca78d41df356f419306fdc0cb168c`
- `rustfs/rc:v0.1.36@sha256:ab024bfebee49a750ce886b4c70963ccd9ddaa03f491704a90710641d7a26699` (client only)

Host ports are published on loopback and discovered with
`docker compose port`. The host-facing manifest records only `127.0.0.1`
endpoints, the derived DB name (`.` and `-` folded to `_`), bucket, and
`run/<RUN_ID>` prefix. The in-compose RustFS alias `http://rustfs:9000` is
used by `rustfs-init` and is not written to the manifest.
`RUSTFS_UNSAFE_BYPASS_DISK_CHECK=true` is set because this profile is a
single-volume test topology. Both services skip `fsync` (`fsync=off` for
PostgreSQL, `RUSTFS_DURABILITY_MODE=none` for RustFS): the data is disposable, and
per-write flushes can take longer than the timeouts under test on a slow disk.
`setup.sh` / `check-ready.sh` share a
hard-capped 120-second deadline that covers `compose up` and health waits.

## Commands

```bash
cp .env.test.example .env.test   # test-only credentials; file is ignored
export RUN_ID="pt01-$(id -u)-$$"
scripts/test-infra/setup.sh
scripts/test-infra/check-ready.sh
scripts/test-infra/init-bucket.sh
scripts/test-infra/assert-empty-db.sh
scripts/test-infra/object-roundtrip.sh
scripts/test-infra/teardown.sh
scripts/test-infra/assert-cleaned.sh
scripts/test-infra/isolation-test.sh
```

`setup.sh` is the only bootstrap exception: it may start labeled services
before `endpoints.json` exists, then writes
`.tmp/test-infra/<RUN_ID>/endpoints.json` (loopback endpoints, no secrets).
Later scripts and `orion-test-support` harnesses must load `.env.test` and that
manifest. `cargo test -p orion-test-support --test contract_harness` is
offline. The ignored `infra_harness` target uses the common integration
procedure:

```bash
export RUN_ID="pt01-harness-$(id -u)-$$"
trap 'scripts/test-infra/teardown.sh' EXIT
scripts/test-infra/setup.sh || exit 1
scripts/test-infra/check-ready.sh || exit 1
scripts/test-infra/assert-empty-db.sh || exit 1
cargo test -p orion-test-support --test infra_harness -- --ignored || exit 1
scripts/test-infra/teardown.sh || exit 1
scripts/test-infra/assert-cleaned.sh || exit 1
trap - EXIT
```

`--fail-after postgres` and `--fail-after bucket` exist only for isolation
failure injection. Teardown verifies `orion2.test.owner=pt01-03` on
containers, volumes, and networks for this `RUN_ID` before
`compose down --volumes`, and does not prune unrelated Docker resources.

## Black-box fixture (PT01-04B)

`pt01-blackbox-fixture` is a test-only binary. It is not an Orion server.
`scripts/ci/run-blackbox.sh` runs `cargo test -p orion-test-support --test blackbox`
with a 300s overall bound and 30s per-case bound on startup and socket I/O.
Each fixture is its own process group. On timeout, panic, or leftover
children, the harness and wrapper send SIGTERM, wait up to 5s, then
SIGKILL the fixture process tree, reap, and fail if any residual
`pt01-blackbox-fixture` process remains.
