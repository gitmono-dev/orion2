# PT03-03 verification

Date: 2026-09-14
Owner: orion2 repository maintainer
Card: PT03-03
Compatible baseline: `b9232c342587978f4016680f9cfdcf74f699640d`
Source SHA: `c8ccf901bfe62f2e76b35ce6dae3ef520ce5011c`
RUN_ID: `pt03-1000-goal`

## Tool versions

| tool | version |
|---|---|
| rustc | 1.98.0 (88d9e12ae 2026-08-18), commit-hash `88d9e12ae178fab0fb5cc050a94da85685d449ea`, host `x86_64-unknown-linux-gnu` |
| cargo | 1.98.0 (797e8a9bc 2026-08-05) |
| python3 | 3.14.7 |
| libra | 0.22.19 |

## Commands

Service procedure through `log_cursor`, then focused `log_lease`. Ignored tests used `-- --ignored --nocapture`.

### `assert_pt03_cargo_test orion-db log_lease`

`cargo test` exit 0. `parse_cargo_counts.py --json --name log_lease` :

```json
{"status": "ok", "passed": 9, "failed": 0, "ignored": 0, "running_max": 9, "name": "log_lease"}
```

Cases: claimed/acked success; expired/wrong worker/wrong attempt/L1 after L2 → `stale_lease`; `lock_log_cursor_in_txn` visible row; `mark_log_writing` pending→writing and complete reject; empty finalize `invalid_request`; expected mismatch `conflict`; illegal manifest key `invalid_request`; complete same key+expected Ok; cross-env `not_found`; rollback does not write; `information_schema` has no log body columns.

Preceding focused gates in the same RUN_ID: `infra_harness` passed=1; `migrate` passed=7; `log_cursor` passed=8.

### Rust gates

- `cargo fmt --all --check` exit 0
- `cargo clippy --workspace --all-targets -- -D warnings` exit 0
- `cargo build --workspace --tests` exit 0
- `cargo test --workspace` pass; ignored Postgres/S3 tests were not run in this command

## Out-of-scope confirmation

No object PUT. No new SQL migration. No new lifecycle event_type. No HTTP/WS/SSE server. `ws.rs` not modified.

## Review closure

2026-09-14 Codex `codex exec --skip-git-repo-check -s read-only` session `01a09a31-3f85-73f0-8d4f-9fe65e402be0` (model gpt-5.6-terra) gave **PASS**. Prior R1 `01a09a2d-1060-7ed2-8165-8b5bee7eadb5` is superseded. No remaining P0/P1 findings.
