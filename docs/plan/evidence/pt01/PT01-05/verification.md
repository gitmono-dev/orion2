# PT01-05 verification

Date: 2026-09-12
Owner: orion2 repository maintainer
Card: PT01-05
Compatible baseline: `9f4491d7289ce990c67bc70488a5ca30f91c56d1` (PT01-04B evidence commit)
Source SHA: `567c4f40514efe4b21dde4aaba76c90012b092c3` (quay.io mc pin; remote CI green). Prior: `0ad9f9b3b9fc5977a36d3ed2795d7d01c670347a`, `451bc172bec1a9e52f7b4ecf286ce98da19ac45f`, `d0adfa7bd61ec0edee38f2536884c6b13994f89f`.

## Commands

Local export-first run with `RUN_ID=pt01-ci-1000-1572120`:

| command | result |
|---|---|
| `cargo fmt --all --check` | pass |
| `cargo clippy --workspace --all-targets -- -D warnings` | pass |
| `cargo build --workspace --tests` | pass |
| `cargo test --workspace` | pass (required integration/black-box targets non-zero; lib/doc targets may report 0 tests) |
| `cargo test -p orion-test-support --test blackbox -- --nocapture` | 6 passed |
| `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml` | `workflow ok` |
| `scripts/ci/run-blackbox.sh` | 6 passed; no residual fixture |
| `scripts/ci/run-integration.sh` | setup/ready/init/empty/roundtrip, infra_harness 1 passed, teardown/assert-cleaned, isolation-test passed |
| `scripts/ci/collect-evidence.sh "artifacts/pt01/$RUN_ID"` | sanitized counts written |
| `scripts/ci/check-evidence.sh "artifacts/pt01/$RUN_ID"` | `evidence ok` |

### Case counts

| target | passed |
|---|---|
| bootstrap | 10 |
| wire_fixtures | 4 |
| schema_snapshot | 2 |
| rejection_cases | 6 |
| contract_harness | 3 |
| fake_worker | 7 |
| fake_vm | 5 |
| blackbox | 6 |
| infra_harness | 1 |

Artifact path: `artifacts/pt01/pt01-ci-1000-1572120/` (ignored; not committed). Secret scan passed. Fixture/server boundary unchanged: black-box fixture is not an Orion server.

Remote workflow URL: https://github.com/gitmono-dev/orion2/actions/runs/34702859688 (`conclusion=success`, HEAD `567c4f40514efe4b21dde4aaba76c90012b092c3`, artifact `pt01-pt01-ci-34702859688-1`).

## Review closure

2026-09-12 Codex `codex exec --skip-git-repo-check -s read-only` session `01a09640-17b9-7bc2-9b8e-33b97c237466` (model gpt-5.6-terra) gave **PASS**. Follow-up session `01a09645-5681-7880-a939-0e69cc7acb50` after the quay.io mc pin also gave **PASS**. No open P0/P1 findings.
