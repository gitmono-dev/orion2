# PT03-08 verification

Date: 2026-09-14
Owner: orion2 repository maintainer
Card: PT03-08
Compatible baseline: `6aee1541de64320713838948e1f59c895cf2c0e0`
Source SHA: `859e4d2e6e799a713b6e87147de7527c66869e63`
RUN_ID: `pt03-1000-goal`

## Tool versions

| tool | version |
|---|---|
| rustc | 1.98.0 (88d9e12ae 2026-08-18), commit-hash `88d9e12ae178fab0fb5cc050a94da85685d449ea`, host `x86_64-unknown-linux-gnu` |
| cargo | 1.98.0 (797e8a9bc 2026-08-05) |
| python3 | 3.14.7 |
| libra | 0.22.19 |
| aws-sdk-s3 | 1.146.1 |
| aws-credential-types | 1.3.0 |

## Commands

### `assert_pt03_cargo_test orion-logs rustfs -- --ignored --nocapture`

`cargo test` exit 0. Counts:

```json
{"status": "ok", "passed": 3, "failed": 0, "ignored": 0, "running_max": 3, "name": "rustfs"}
```

Cases: two chunks GET on a new client including fixture `ws/output.success.json` chunk via claim `lease_id`; finalize GET manifest then `complete_attempt`; purge then chunk/manifest `not_found`; unauthenticated GET status != 200; `complete_attempt` before finalize does not write manifest. Domain keys start with `environment/` (not `run/<RUN_ID>`).

`test -z "$(libra diff --no-color -- crates/orion-contracts/src/ws.rs)"` (empty).

### Rust gates

- `cargo fmt --all --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo build --workspace --tests`
- `cargo test --workspace` (ignored tests not run)

## Out-of-scope confirmation

No local log files. No Mega host. No presign. No CI script (PT03-09). No `plan-long.md` 已實現.

## Review closure

2026-09-14 Codex `codex exec --skip-git-repo-check -s read-only` session `01a09a57-345d-7883-ace1-127f804ed6bc` (model gpt-5.6-terra) gave **PASS**. No remaining P0/P1 findings.
