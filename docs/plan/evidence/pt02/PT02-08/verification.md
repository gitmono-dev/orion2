# PT02-08 verification

Date: 2026-09-13
Owner: orion2 repository maintainer
Card: PT02-08
Compatible baseline (pre-card HEAD): `5c945b8093586de2669f39326012e4f806ff6d04`
Source SHA: `6f616ab0b4ba889d95507e8444302baf8735b928`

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

### PT02 DB 驗證程序 through crash_windows

`RUN_ID=pt02-1000-1496697` (password not recorded).

- `cargo test -p orion-db --test crash_windows -- --ignored`: 15 passed
- `cargo test -p orion-db --test images -- --ignored`: 11 passed
- `cargo test -p orion-db --test log_cursor -- --ignored`: 8 passed

Cases: rollback submit; commit+reconnect; concurrent claim; stale complete; retry then old lease complete stale; expire then another worker reclaim (accepted task not deleted); same-worker L1/L2 stale complete; expire rollback; expire limit residual has_more; connect URL host is not mega; retry/claim/ack/nack/complete in_txn rollback plus committed visibility on a new PgPool.

### `cargo test --workspace`

pass; ignored Postgres tests stay ignored.

## Out-of-scope confirmation

No schema change, no Docker kill, no migrate revert, no KVM, no server process restart, `ws.rs` unmodified.

## Review closure

2026-09-13 Codex `codex exec --skip-git-repo-check -s read-only`:

- FAIL session `01a09944-e0b1-7940-a044-bf120a775c42` (missing in_txn rollback/new-pool coverage for retry/claim/ack/nack/complete)
- PASS session `01a09947-e6bb-7aa1-a82c-29d555300027` (model gpt-5.6-terra). No remaining P0/P1 findings.
