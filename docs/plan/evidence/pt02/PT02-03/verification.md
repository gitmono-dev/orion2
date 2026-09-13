# PT02-03 verification

Date: 2026-09-13
Owner: orion2 repository maintainer
Card: PT02-03
Compatible baseline (pre-card HEAD): `dc8d9c43728a48e7edba81f8f7a86ddae6fd09e9`
Source SHA: `a1346f9a32ede955365182e8636cf2708b447ce5`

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

### `cargo test -p orion-contracts --test rejection_cases`

```
running 9 tests
test result: ok. 9 passed; 0 failed; 0 ignored
```

Includes `persistence_error_codes_are_conflict_and_not_found`.

### PT02 DB 驗證程序 through tasks

`RUN_ID=pt02-1000-1464857` (password not recorded).

- migrate ignored: 7 passed
- `assert-schema.sh`: schema v1 confirmed
- `cargo test -p orion-db --test tasks -- --ignored`: 13 passed

Cases: ensure_environment idempotent; atomic submit; new-pool visibility; idempotent replay; canonical conflict; first-seen dedupe; canonical order conflict; retry from failed with updated_at; retry non-failed conflict; cross-env not_found; illegal target; >256 unique targets; submit_in_txn rollback.

### `cargo test --workspace`

pass; ignored Postgres tests stay ignored.

## Out-of-scope confirmation

No lease APIs, no WS/HTTP server, no `0002` migration, `ws.rs` unmodified.

## Review closure

2026-09-13 Codex `codex exec --skip-git-repo-check -s read-only` session `01a09926-684e-7432-8692-7ff7f045e4dc` (model gpt-5.6-terra) gave **PASS**. No remaining P0/P1 findings.
