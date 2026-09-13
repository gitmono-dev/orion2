# PT02-01 verification

Date: 2026-09-13
Owner: orion2 repository maintainer
Card: PT02-01
Compatible baseline (pre-card HEAD): `a80618fb00290f91abdb13dbe35dde2d8cab20c3`
Source SHA: `ed56625b2ac90fa2b27d927c3251daafd74a43ad`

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
| getrandom | 0.2.17 |

## Commands

### `cargo test -p orion-db --test bootstrap`

```
running 8 tests
test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
```

Non-zero case count: 8.

Cases:

- `seq_id_generator_increments_and_matches_validate_id`
- `seq_id_generator_rejects_unknown_prefix`
- `seq_id_generator_fails_when_counter_exhausted`
- `frozen_clock_advances`
- `persistence_constants_match_plan`
- `source_does_not_call_sqlx_migrate_macro`
- `cargo_metadata_lists_orion_db_without_mega`
- `cargo_build_workspace_tests_without_database_url` (`env -u DATABASE_URL cargo build --workspace --tests`)

### `cargo test -p orion-test-support --test connect_url`

```
running 3 tests
test result: ok. 3 passed; 0 failed; 0 ignored
```

Non-zero case count: 3. Debug/Display of `postgres_connect_url` do not contain the password; non-loopback hosts are rejected.

### `python3 scripts/check-no-conflict-markers.py`

exit 0. Scans `libra diff --name-only` working-tree files and `libra diff --staged --name-only` via `libra show :<path>`.

### `python3 scripts/check-ignore-sync.py`

exit 0.

### Libra ignore / keep

- `libra check-ignore target/` exit 0, stdout contains `target/`
- `libra check-ignore Cargo.lock` exit 1
- `libra check-ignore .env.test` exit 0
- `libra ls-files Cargo.lock` contains `Cargo.lock`
- `libra ls-files --error-unmatch Cargo.lock` exit 0

### `cargo metadata --no-deps --format-version 1`

Packages: `orion-contracts`, `orion-db`, `orion-test-support`.

### `cargo metadata --format-version 1`

Output does not contain `callisto`, `sea-orm`, or `/mega/`.

### `cargo fmt --all --check`

exit 0

### `cargo check -p orion-db`

exit 0

### `cargo clippy --workspace --all-targets -- -D warnings`

exit 0

### `cargo test --workspace`

pass; `infra_harness` remains ignored. No ignored Postgres tests were run for this card.

## Out-of-scope confirmation

No HTTP/WS/SSE server. No `sqlx::migrate!` in `orion-db/src`. No domain tables. `orion-contracts` still does not depend on sqlx. User README was not modified.

## Review closure

2026-09-13 Codex `codex exec --skip-git-repo-check -s read-only` session `01a0990c-f35c-7752-8daf-e20764e7b502` (model gpt-5.6-terra) gave **PASS**. Prior session `01a09909-7e16-7a00-86c7-75c65a53c995` FAIL is superseded. No remaining P0/P1 findings.
