# PT02-02 verification

Date: 2026-09-13
Owner: orion2 repository maintainer
Card: PT02-02
Compatible baseline (pre-card HEAD): `393b5803096ee571a100409d649b62768e7d0417`
Source SHA: `ba438d412c82fc28efaae8f1000f034950798366`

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

### `cargo test -p orion-contracts --test wire_fixtures`

```
running 4 tests
test result: ok. 4 passed; 0 failed; 0 ignored
```

Non-zero case count: 4. Includes `object_key.image` success roundtrip.

### `cargo test -p orion-contracts --test schema_snapshot`

```
running 2 tests
test result: ok. 2 passed; 0 failed; 0 ignored
```

Non-zero case count: 2. Snapshot `schema.image-object-key.json` present.

### `cargo test -p orion-contracts --test rejection_cases`

```
running 8 tests
test result: ok. 8 passed; 0 failed; 0 ignored
```

Non-zero case count: 8. Image key: inventory success roundtrip plus traversal, environment-boundary, and non-sha256 rejection.

### PT02 DB 驗證程序 through `assert-schema.sh`

`RUN_ID=pt02-1000-1422623` (password not recorded).

- `scripts/test-infra/setup.sh` / `check-ready.sh` / `init-bucket.sh` / `assert-empty-db.sh` / `object-roundtrip.sh`: pass
- `cargo test -p orion-test-support --test infra_harness -- --ignored`: 1 passed
- second `assert-empty-db.sh`: empty public confirmed
- `cargo test -p orion-db --test migrate -- --ignored`: 7 passed (plus 1 non-ignored SQL static case when run without `--ignored`)
- `scripts/test-infra/assert-schema.sh`: `schema v1 confirmed`
- teardown / `assert-cleaned.sh`: pass

Ignored migrate cases (non-zero):

- `migrate_applies_to_empty_public_schema`
- `inventory_table_set_matches_and_forbidden_names_are_absent`
- `child_insert_without_environment_fails_and_with_environment_succeeds`
- `illegal_digest_and_object_key_are_rejected`
- `null_environment_digest_and_object_key_are_rejected` (SQLSTATE 23502)
- `lifecycle_fk_rejects_missing_task_and_duplicate_target_path_fails`
- `illegal_id_is_rejected_by_named_check`

Offline: `schema_sql_does_not_seed_environments_or_create_mega_tables` (not ignored).

### `cargo fmt --all --check`

exit 0

### `cargo test --workspace`

pass; ignored Postgres tests remain ignored. No Docker required.

## Out-of-scope confirmation

No HTTP/WS/SSE server. `ws.rs` / `WsMessage` unmodified. No repository APIs. No `0002_forward_worker_protocol.sql`. `assert-empty-db.sh` still requires 0 public tables. Migration does not seed environments. No log content columns.

## Review closure

2026-09-13 Codex `codex exec --skip-git-repo-check -s read-only` session `01a0991d-707e-7493-a77e-c1078821f297` (model gpt-5.6-terra) gave **PASS**. Prior session `01a0991a-b147-7991-9bc0-2ff6449a5350` FAIL (success roundtrip missing from `rejection_cases`) is superseded. No remaining P0/P1 findings.
