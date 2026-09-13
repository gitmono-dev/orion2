# PT03-01 verification

Date: 2026-09-14
Owner: orion2 repository maintainer
Card: PT03-01
Compatible baseline (pre-card HEAD): `c319252931598bdb21731c808f5f51ec4ad92833`

## Tool versions

| tool | version |
|---|---|
| rustc | 1.98.0 (88d9e12ae 2026-08-18), commit-hash `88d9e12ae178fab0fb5cc050a94da85685d449ea`, host `x86_64-unknown-linux-gnu` |
| cargo | 1.98.0 (797e8a9bc 2026-08-05) |
| rust-toolchain.toml | `channel = "1.98.0"` with `rustfmt` and `clippy` |
| python3 | 3.14.7 |
| libra | 0.22.19 |
| async-trait | 0.1.92 (`Cargo.lock`) |
| sqlx | 0.8.6 (`Cargo.lock`) |
| tokio | 1.53.1 |
| chrono | 0.4.45 |

## Commands

### `assert_pt03_cargo_test orion-logs bootstrap`

`cargo test` exit 0. `parse_cargo_counts.py --json --name bootstrap` :

```json
{"status": "ok", "passed": 6, "failed": 0, "ignored": 0, "running_max": 6, "name": "bootstrap"}
```

Cases: constants, Memory Created/Exists (original body kept), missing GET `not_found` + idempotent delete, no unwrap/expect/panic/`std::fs::write` in `src`, metadata lists four packages without Mega/aws-sdk-s3, `env -u DATABASE_URL cargo build --workspace --tests`.

### `assert_pt03_cargo_test orion-test-support connect_url`

`cargo test` exit 0. Counts: `passed=6`, `failed=0`, `status=ok`. Debug/Display of `s3_connect` do not contain the secret; non-loopback/`localhost`/https/Mega hosts rejected.

### `python3 scripts/check-no-conflict-markers.py`

exit 0

### `python3 scripts/check-ignore-sync.py`

exit 0

### Libra ignore / keep

- `libra check-ignore target/` exit 0, stdout contains `target/`
- `libra check-ignore Cargo.lock` exit 1
- `libra check-ignore .env.test` exit 0
- `libra ls-files --error-unmatch Cargo.lock` exit 0

### `cargo metadata --no-deps --format-version 1`

Packages: `orion-contracts`, `orion-db`, `orion-logs`, `orion-test-support`.

### `cargo metadata --format-version 1`

Output does not contain `callisto`, `sea-orm`, `/mega/`, or `aws-sdk-s3`.

### Rust gates

- `cargo fmt --all --check` exit 0
- `cargo clippy --workspace --all-targets -- -D warnings` exit 0
- `cargo build --workspace --tests` exit 0
- `cargo test --workspace` pass; ignored Postgres/S3 tests were not run
- `cargo check -p orion-logs` exit 0

## Out-of-scope confirmation

No HTTP/WS/SSE server. No aws-sdk. No append/finalize/hub. `ws.rs` not modified. User README was not modified.

## Review closure

2026-09-14 Codex `codex exec --skip-git-repo-check -s read-only` session `01a09a13-0969-7a43-876a-0ff11b9ec63e` (model gpt-5.6-terra) gave **PASS**. No remaining P0/P1 findings.
