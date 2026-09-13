# PT03-06 verification

Date: 2026-09-14
Owner: orion2 repository maintainer
Card: PT03-06
Compatible baseline: `571c4e767f7ab2c6e10e0a6ee339d863c0da54d3`
Source SHA: `7037f2fb2d23f9e57fe5db2ceae7ecc472b1d32d`
RUN_ID: `pt03-1000-goal`

## Tool versions

| tool | version |
|---|---|
| rustc | 1.98.0 (88d9e12ae 2026-08-18), commit-hash `88d9e12ae178fab0fb5cc050a94da85685d449ea`, host `x86_64-unknown-linux-gnu` |
| cargo | 1.98.0 (797e8a9bc 2026-08-05) |
| python3 | 3.14.7 |
| libra | 0.22.19 |

## Commands

### `assert_pt03_cargo_test orion-logs resume -- --ignored --nocapture`

`cargo test` exit 0. Counts:

```json
{"status": "ok", "passed": 4, "failed": 0, "ignored": 0, "running_max": 4, "name": "resume"}
```

Cases: disconnect after seq1 then `read_logs(after_sequence=1)` returns seq2 only; limit=2 sets `next_cursor=2` then remaining seq3; limit 0 and 101 `invalid_request`; cross-env `not_found`; orphan PUT at seq2 is not returned while committed=1.

### Rust gates

- `cargo fmt --all --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo build --workspace --tests`
- `cargo test --workspace` (ignored tests not run)

## Out-of-scope confirmation

No TCP/HTTP listen. No RetryingStore. No RustFS. No `ws.rs` change.

## Review closure

2026-09-14 Codex `codex exec --skip-git-repo-check -s read-only` session `01a09a48-18df-7121-8eb6-6f2ef6288205` (model gpt-5.6-terra) gave **PASS**. No remaining P0/P1 findings.
