# PT03-05 verification

Date: 2026-09-14
Owner: orion2 repository maintainer
Card: PT03-05
Compatible baseline: `eb63642bf30446a3aa098db06e880df636b5aa78`
Source SHA: `c0734bec42cab287490688dca5da347fef919e9b`
RUN_ID: `pt03-1000-goal`

## Tool versions

| tool | version |
|---|---|
| rustc | 1.98.0 (88d9e12ae 2026-08-18), commit-hash `88d9e12ae178fab0fb5cc050a94da85685d449ea`, host `x86_64-unknown-linux-gnu` |
| cargo | 1.98.0 (797e8a9bc 2026-08-05) |
| python3 | 3.14.7 |
| libra | 0.22.19 |

## Commands

### `assert_pt03_cargo_test orion-logs hub` (no `--ignored`)

`cargo test` exit 0. Counts:

```json
{"status": "ok", "passed": 1, "failed": 0, "ignored": 1, "running_max": 2, "name": "hub"}
```

Case: lagged subscriber after `HUB_CAPACITY+1` publishes maps `RecvError::Lagged` through `LogHub::lagged_is_unavailable` to `unavailable`. No Docker.

### `assert_pt03_cargo_test orion-logs hub -- --ignored --nocapture`

`cargo test` exit 0. Counts:

```json
{"status": "ok", "passed": 1, "failed": 0, "ignored": 0, "running_max": 1, "name": "hub"}
```

Case: subscribe, append seq 1, receive `log.chunk` (encode frame has `id:`/`event:`/`data:`), finalize, receive `log.complete`.

`crates/orion-logs/tests/append.rs` has no working-tree diff.

### Rust gates

- `cargo fmt --all --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo build --workspace --tests`
- `cargo test --workspace` (ignored tests not run)

## Out-of-scope confirmation

No TCP/HTTP listen. No `read_logs`. No ADR-PT03-04 sequence-table change. No `expected_last_sequence` rule change.

## Review closure

2026-09-14 Codex `codex exec --skip-git-repo-check -s read-only` session `01a09a43-8cb3-78f2-80c9-2ca970d851dd` (model gpt-5.6-terra) gave **PASS**. No remaining P0/P1 findings.
