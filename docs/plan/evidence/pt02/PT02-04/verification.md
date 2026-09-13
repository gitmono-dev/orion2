# PT02-04 verification

Date: 2026-09-13
Owner: orion2 repository maintainer
Card: PT02-04
Compatible baseline (pre-card HEAD): `cc941afe1731d1f659484017b8ae994be1af6f9d`
Source SHA: `2f700c23cb9c9043adb7776c06f40f979ee54a27`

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

Includes `persistence_error_codes_are_conflict_and_not_found` covering `stale_lease`.

### PT02 DB 驗證程序 through leases

`RUN_ID=pt02-1000-1496697` (password not recorded).

- migrate ignored: 7 passed
- `assert-schema.sh`: schema v1 confirmed
- `cargo test -p orion-db --test tasks -- --ignored`: 13 passed
- `cargo test -p orion-db --test leases -- --ignored`: 16 passed

Cases: unregistered claim conflict; JWT credential rejected; duplicate and concurrent register conflict; claim sets running and TTL 60s; heartbeat extends expires_at; concurrent claim; busy worker Ok(None); ack true; nack requeue; acked then nack conflict; complete success; wrong worker stale_lease; expire batch limit=2 has_more; limit 0/101 invalid; disconnect does not change lease; revoke superseded and attempt.updated_at; expire_in_txn rollback; same-worker L1/L2 stale complete.

### `cargo test --workspace`

pass; ignored Postgres tests stay ignored.

## Out-of-scope confirmation

No WS/HTTP/SSE server, `ws.rs` unmodified, no `0002` migration, no target_status/images/log_cursor APIs.

## Review closure

2026-09-13 Codex `codex exec --skip-git-repo-check -s read-only`:

- FAIL session `01a09930-6ca5-71a1-b107-680d958b3914` (concurrent register unique violation mapped to invalid_request)
- FAIL session `01a09933-715e-7973-8c12-9e74d4bef721` (revoke wrote last_seen_at)
- PASS session `01a09934-b840-78b0-9098-5067699d4c72` (model gpt-5.6-terra). No remaining P0/P1 findings.
