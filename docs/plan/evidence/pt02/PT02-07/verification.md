# PT02-07 verification

Date: 2026-09-13
Owner: orion2 repository maintainer
Card: PT02-07
Compatible baseline (pre-card HEAD): `70792ef72121bfe61b2d627bef91ced56d2cccc3`
Source SHA: `496c2ebc36c2a611f9e51b2eac1bdd23f84fd9fb`

## Tool versions

| tool | version |
|---|---|
| rustc | 1.98.0 (88d9e12ae 2026-08-18), commit-hash `88d9e12ae178fab0fb5cc050a94da85685d449ea`, host `x86_64-unknown-linux-gnu` |
| cargo | 1.98.0 (797e8a9bc 2026-08-05) |
| python3 | 3.14.7 |
| libra | 0.22.19 |
| sqlx | 0.8.6 |
| tokio | 1.53.1 |
| chrono | 0.4.45 |

## Commands

### PT02 DB 驗證程序 through log_cursor

`RUN_ID=pt02-1000-1496697` (password not recorded).

- `cargo test -p orion-db --test log_cursor -- --ignored`: 8 passed
- `cargo test -p orion-db --test images -- --ignored`: 11 passed

Cases: init sequence=0 status pending manifest NULL; monotonic +1 advance; gap and backtrack invalid_request and row unchanged; information_schema has no log_output/log_output_file/chunk/body; cross-env init/advance not_found; duplicate init conflict; init_log_cursor_in_txn rollback; committed init visible on a new PgPool.

### `cargo test --workspace`

pass; ignored Postgres tests stay ignored.

## Out-of-scope confirmation

No SSE, no S3 PUT, no chunk bytes, no worker output API, no lease_id on log cursor APIs, `ws.rs` unmodified.

## Review closure

2026-09-13 Codex `codex exec --skip-git-repo-check -s read-only`:

- PASS session `01a09942-3a68-71f0-ae25-09df00b1ac96` (model gpt-5.6-terra). No remaining P0/P1 findings.
