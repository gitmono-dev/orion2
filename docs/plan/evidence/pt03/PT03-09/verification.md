# PT03-09 verification

Date: 2026-09-14
Owner: orion2 repository maintainer
Card: PT03-09
Compatible baseline (pre-card HEAD): `c1ae6f5817d90890916dfcb418fd7ad9eda2d127`
Source SHA: `328d12e2446fdf3d775f642ebc0dc1e61f9649fd`
RUN_ID: `pt03-ci-1000-local`

## Tool versions

| tool | version |
|---|---|
| rustc | 1.98.0 (88d9e12ae 2026-08-18), commit-hash `88d9e12ae178fab0fb5cc050a94da85685d449ea`, host `x86_64-unknown-linux-gnu` |
| cargo | 1.98.0 (797e8a9bc 2026-08-05) |
| rust-toolchain.toml | `channel = "1.98.0"` with `rustfmt` and `clippy` |
| python3 | 3.14.7 |
| libra | 0.22.19 |
| PyYAML | 6.0.3 (required by `validate-workflow.py`) |

## Commands

### Ignore / keep / conflict

- `python3 scripts/check-ignore-sync.py`: exit 0
- `libra check-ignore target/`: exit 0, stdout contains `target/`
- `libra check-ignore Cargo.lock`: exit 1
- `libra check-ignore .env.test`: exit 0, stdout contains `.env.test`
- `libra ls-files --error-unmatch Cargo.lock docs/plan/plan-20260914.md`: exit 0
- `python3 scripts/check-no-conflict-markers.py`: exit 0

### Global Rust gates

- `cargo fmt --all --check`: exit 0
- `cargo clippy --workspace --all-targets -- -D warnings`: exit 0
- `cargo build --workspace --tests`: exit 0
- `cargo test --workspace`: pass; ignored Postgres/S3/log tests stay ignored (no Docker required)
- `cargo test -p orion-test-support --test blackbox -- --nocapture`: 6 passed

### Workflow validator

`python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml`: `workflow ok`. Display name is `orion2 CI`. Workflow has no `continue-on-error`. `timeout-minutes: 75` is under `jobs.pt01`. Unindented `timeout-minutes` is rejected. Missing PyYAML is a validation failure.

### PT03 CI 驗證程序

`RUN_ID=pt03-ci-1000-local`. Artifact directory remains `artifacts/pt01/${RUN_ID}`. No `artifacts/pt03/` directory.

- `python3 scripts/ci/validate-workflow.py .github/workflows/ci.yml`: `workflow ok`
- `scripts/ci/run-integration.sh`: exit 0; isolation-test passed; teardown cleaned
- `scripts/ci/collect-evidence.sh "artifacts/pt01/${RUN_ID}"`: parsed existing logs; did not re-run ignored tests
- `scripts/ci/check-evidence.sh "artifacts/pt01/${RUN_ID}"`: `evidence ok`

orion-db / orion-logs ignored target counts from `counts/<target>.json` (`passed≥1`, `failed==0`, `status==ok`):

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
| log_lease | 9 |
| append | 7 |
| hub | 1 |
| resume | 4 |
| rustfs | 3 |

## Remote CI

```
gh run view 34753339490 --repo gitmono-dev/orion2 --json url,conclusion,headSha
```

```json
{"conclusion":"success","headSha":"5fc5f6e8990d929dc0d84ca96f5b44b600363f36","url":"https://github.com/gitmono-dev/orion2/actions/runs/34753339490"}
```

Workflow name: `orion2 CI`. After this green run, `plan-long.md` PT-03 is 已實現. PT-04–PT-10 remain 候選.

## Out-of-scope confirmation

No production deploy, KVM, or MegaUI E2E. `.gitignore` / `.libraignore` unchanged (no `artifacts/pt03/` path). `ws.rs` unmodified. `plan-long.md` PT-04–PT-10 remain 候選.

## Review closure

2026-09-14 Codex `codex exec --skip-git-repo-check -s read-only` (model gpt-5.6-terra):

- R1 FAIL session `01a09a63-748d-7333-9787-eed9748bd78c` (unindented `timeout-minutes`)
- R2 FAIL session `01a09a66-3c43-79b1-8bb0-a4b638dca13a` (optional PyYAML fallback)
- R3 PASS session `01a09a68-b5a4-7b61-b5bc-5c0eb36650ec`
- close-out PASS session `01a09a7a-22ea-7bc3-baec-6798f7395991`

No remaining P0/P1 findings.
