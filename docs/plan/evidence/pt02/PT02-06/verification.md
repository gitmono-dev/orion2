# PT02-06 verification

Date: 2026-09-13
Owner: orion2 repository maintainer
Card: PT02-06
Compatible baseline (pre-card HEAD): `d1d8b0b9cdd24b378e4007f5a2ac4871e15ae855`
Source SHA: `e9060846cb3acb331febe56a0cb54ff37d1bc29e`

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

### PT02 DB 驗證程序 through images

`RUN_ID=pt02-1000-1496697` (password not recorded).

- `cargo test -p orion-db --test images -- --ignored`: 11 passed
- `cargo test -p orion-db --test target_status -- --ignored`: 7 passed

Cases: register writes ImageObjectKey grammar and enabled=false; illegal digest invalid_request; traversal environment invalid_request; list is environment isolated; limit=2 two-page keyset with third row only on page 2; limit 0 and 101 invalid_request; illegal cursor invalid_request; duplicate digest conflict (same digest allowed in another environment); register_image_in_txn rollback; committed register visible on a new PgPool; set_image_enabled cross-env not_found.

### `cargo test --workspace`

pass; ignored Postgres tests stay ignored.

## Out-of-scope confirmation

No presign, no object store writes, no HTTP image APIs, no log body, `ws.rs` unmodified.

## Review closure

2026-09-13 Codex `codex exec --skip-git-repo-check -s read-only`:

- PASS session `01a0993e-ae56-70d3-bd7d-e009d6d113be` (model gpt-5.6-terra). No remaining P0/P1 findings.
