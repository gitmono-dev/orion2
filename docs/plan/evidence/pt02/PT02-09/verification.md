# PT02-09 verification

Date: 2026-09-13
Owner: orion2 repository maintainer
Card: PT02-09
Compatible baseline (pre-card HEAD): `6c736400f08b14cc24676aa9469a355407afa3ce`
Source SHA: `18d238f305799d3e03d78a12a47983a1e8ce7647`

## Tool versions

| tool | version |
|---|---|
| rustc | 1.98.0 (88d9e12ae 2026-08-18), commit-hash `88d9e12ae178fab0fb5cc050a94da85685d449ea`, host `x86_64-unknown-linux-gnu` |
| cargo | 1.98.0 (797e8a9bc 2026-08-05) |
| rust-toolchain.toml | `channel = "1.98.0"` with `rustfmt` and `clippy` |
| python3 | 3.14.7 |
| libra | 0.22.19 |
| sqlx | 0.8.6 (`Cargo.lock`) |
| tokio | 1.53.1 |
| chrono | 0.4.45 |

## Commands

### Ignore / keep / conflict

- `python3 scripts/check-ignore-sync.py`: exit 0
- `libra check-ignore target/`: exit 0, stdout contains `target/`
- `libra check-ignore Cargo.lock`: exit 1
- `libra check-ignore .env.test`: exit 0, stdout contains `.env.test`
- `libra ls-files --error-unmatch Cargo.lock docs/plan/plan-20260913.md`: exit 0
- `python3 scripts/check-no-conflict-markers.py`: exit 0

### Global Rust gates

- `cargo fmt --all --check`: exit 0
- `cargo clippy --workspace --all-targets -- -D warnings`: exit 0
- `cargo build --workspace --tests`: exit 0
- `cargo test --workspace`: pass; ignored Postgres tests stay ignored (no Docker required)

### Black-box

- `cargo test -p orion-test-support --test blackbox -- --nocapture`: 6 passed
- `scripts/ci/run-blackbox.sh`: 6 passed

### Workflow validator

`python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml`: `workflow ok`. Display name is `orion2 CI`. Workflow has no `continue-on-error`.

### PT02 CI 驗證程序

`RUN_ID=pt02-ci-1000-1844049` (password not recorded). Artifact directory remains `artifacts/pt01/${RUN_ID}`.

- `scripts/ci/run-integration.sh`: exit 0; isolation-test passed; teardown cleaned
- `scripts/ci/collect-evidence.sh "artifacts/pt01/${RUN_ID}"`: parsed existing logs; did not re-run ignored tests
- `scripts/ci/check-evidence.sh "artifacts/pt01/${RUN_ID}"`: `evidence ok`

orion-db ignored target counts from `counts/<target>.json` (`passed≥1`):

| target | passed |
|---|---:|
| migrate | 7 |
| tasks | 13 |
| leases | 16 |
| target_status | 7 |
| images | 11 |
| log_cursor | 8 |
| crash_windows | 15 |
| forward_upgrade | 2 |

`forward_upgrade` cases: isolated DB name differs from primary and is dropped; seeded env/session/lifecycle rows remain after 0002 with `protocol='orion.v1'` and `idx_lifecycle_events_type_created`.

## Remote CI

```
gh run view 34741410087 --repo gitmono-dev/orion2 --json url,conclusion,headSha
```

```json
{"conclusion":"success","headSha":"0d5818ccdc7f2d7f762489756cf4928b497374b2","url":"https://github.com/gitmono-dev/orion2/actions/runs/34741410087"}
```

Workflow name: `orion2 CI`. After this green run, `plan-long.md` PT-02 is 已實現. PT-03–PT-10 remain 候選.

## Out-of-scope confirmation

No production deploy, KVM, or MegaUI E2E. `.gitignore` / `.libraignore` unchanged (no `artifacts/pt02/` path). `ws.rs` unmodified. `plan-long.md` PT-02 not marked 已實現 in this card's implementation commit.

## Review closure

2026-09-13 Codex `codex exec --skip-git-repo-check -s read-only`:

- implementation PASS session `01a0994d-8a11-7db3-ac56-45dcebf16696` (model gpt-5.6-terra)
- close-out PASS session `01a09958-dbc7-70d3-b10c-6457ebdcb84a` (model gpt-5.6-terra)

No remaining P0/P1 findings.
