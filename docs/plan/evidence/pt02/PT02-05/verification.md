# PT02-05 verification

Date: 2026-09-13
Owner: orion2 repository maintainer
Card: PT02-05
Compatible baseline (pre-card HEAD): `2dc3fa31ea55510b2626c6c64f89be772fc53d61`
Source SHA: `6766dc219675375c2d0b43061d96bcd9693b035c`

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

### PT02 DB 驗證程序 through target_status

`RUN_ID=pt02-1000-1496697` (password not recorded).

- `cargo test -p orion-db --test leases -- --ignored`: 16 passed
- `cargo test -p orion-db --test target_status -- --ignored`: 7 passed

Cases: claim then upsert submit target_path; unknown path not_found; same identity upsert updates status/package/name/configuration; cross-env get not_found; wrong/expired lease_id stale_lease and row unchanged; upsert_in_txn rollback; committed upsert visible on a new PgPool.

### `cargo test --workspace`

pass; ignored Postgres tests stay ignored.

## Out-of-scope confirmation

No presign, no image APIs, no log body, no WS parsing, `ws.rs` unmodified.

## Review closure

2026-09-13 Codex `codex exec --skip-git-repo-check -s read-only`:

- FAIL session `01a09938-3436-7bb1-a318-d6c1e2474d63` (missing in_txn rollback/new-pool coverage; identity upsert did not change package/name/configuration)
- PASS session `01a0993a-1141-7321-8a1e-6f2b6d50308c` (model gpt-5.6-terra). No remaining P0/P1 findings.
