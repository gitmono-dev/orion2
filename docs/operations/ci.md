# orion2 CI

Pinned toolchain is `rust-toolchain.toml` (`channel = "1.98.0"` with `rustfmt`
and `clippy`). Remote CI also installs `libra 0.30.108` from
`download.libra.tools` and requires linux-amd64 SHA-256
`0fe136a733b7a5f8b16e5044a8013c2d580fcea73d52570b4df74d26b43bcfb4`.
The binary stays in the runner's temporary directory and is added to
`GITHUB_PATH` without sudo, so real checkout/root fixtures use the required
Libra implementation rather than a Git substitute. Test images stay
digest-pinned in `docker-compose.test.yml`.
This workflow is not an Orion production server and does not store secrets or
raw payloads. The GitHub Actions display name is `orion2 CI`. Job `pt01` sets
`timeout-minutes: 75` (aws-lc compile). `validate-workflow.py` parses the
workflow as YAML with PyYAML (`pyyaml==6.0.3`); missing PyYAML is a
validation failure. Remote CI installs that package before the validator
runs.

## Local export-first sequence

```bash
export RUN_ID="pt03-ci-$(id -u)-$$"
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo build --workspace --tests
cargo test --workspace
cargo test -p orion-test-support --test blackbox -- --nocapture
python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml
python3 scripts/check-ignore-sync.py
cp -n .env.test.example .env.test
scripts/ci/run-blackbox.sh
scripts/ci/run-integration.sh
scripts/ci/collect-evidence.sh "artifacts/pt01/${RUN_ID}"
scripts/ci/check-evidence.sh "artifacts/pt01/${RUN_ID}"
```

`run-integration.sh` runs the PT-01 object-roundtrip and infra harness, then
asserts `public` is empty again, creates `artifacts/pt01/${RUN_ID}/logs`, and
tees every `orion-db` ignored target (`migrate`, `tasks`, `leases`,
`target_status`, `images`, `log_cursor`, `crash_windows`, `forward_upgrade`,
`source_binding`, `cancel_and_lock_order`, `log_lease`), `orion-logs` ignored
target (`append`, `hub`, `resume`, `rustfs`), `orion-server` ignored target
(`http`, `task_source_binding`, `task_cancel`, `ws`, `ws_ack`, `ws_output`,
`sse`, `targets`, `janitor`, `app_state`, `production_bootstrap`,
`production_healthcheck`), `orion-test-support` ignored target (`staging_worker`),
and `orion-worker` ignored targets (`coordinator_lifecycle`, `fake_buck2_flow`) before teardown.
`collect-evidence.sh` parses those existing logs and does not re-run ignored
tests. `check-evidence.sh` requires non-zero passes for each target.
`sanitize.py` reads the tracked example's non-comment values for redaction, and
`check-evidence.sh` rejects those values and fixed credential patterns.

For one focused target, use `scripts/test-infra/with-run.sh` as described in
`operations/server.md`; it provides independent setup/command subprocesses and
EXIT cleanup for its own `RUN_ID`. It does not replace the complete integration
profile or its evidence checks.

Missing `RUN_ID`, Docker, readiness, zero-test targets, leftover fixtures, or
a secret in `artifacts/pt01/<RUN_ID>` all fail non-zero. `run-integration.sh`
keeps the original failing status and still fails if teardown/assert-cleaned
fails.

## Remote job

Remote jobs use the same scripts and:

```bash
export RUN_ID="pt01-ci-${GITHUB_RUN_ID}-${GITHUB_RUN_ATTEMPT}"
```

Evidence includes source SHA, per-target case counts, the artifact directory,
and the GitHub Actions run URL. Black-box uses a 300s overall bound and 30s
per case, then SIGTERM, 5s wait, process-tree SIGKILL/reap.

## Production-rollout local closeout

The 108 cards in `docs/plan/plan-20261030-production-rollout.md` are complete
for the explicitly rebased local and isolated-test scope. Final run
`prd-closeout-20261110t111345z` passed all 33 integration targets: 288 passed,
0 failed, and 0 ignored. Evidence collection and validation returned `evidence
ok`; bootstrap passed 42 cases, healthcheck passed one, and the staging worker
suite passed eight. The isolated 1 GiB restore exercise completed in 34.119
seconds. The with-run lifecycle passed two success cases and one deliberate
failure case; all six cleanup checks and the A/B isolation check passed.

The cutover rehearse, cutover, observe, and isolation modes and the operator
provenance checks also passed locally. These results use fake callers and fake
hosts, do not establish a production rollout, and require no GitHub Actions,
registry, remote Environment, or production access. Temporary evidence and
Python caches are removed after the results are recorded in the plan.
