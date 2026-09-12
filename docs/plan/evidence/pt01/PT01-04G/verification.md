# PT01-04G verification

Date: 2026-09-12
Owner: orion2 repository maintainer
Card: PT01-04G
Compatible baseline: `d6de43cd4c3109562dfb744d2ac0d09f297f9c9d` (PT01-03 evidence commit)
Source SHA: `50d81ed06abc70a13084f9fe01e4df58448af0b9`

## Commands

### `cargo test -p orion-test-support --test contract_harness`

```
running 3 tests
test result: ok. 3 passed; 0 failed; 0 ignored
```

Non-zero case count: 3 (same seed, different RUN_ID isolation, contracts validators).

### Common integration procedure

`export RUN_ID="pt01-harness-$(id -u)-$$"` then setup / check-ready / assert-empty-db /
`cargo test -p orion-test-support --test infra_harness -- --ignored` / teardown / assert-cleaned.

```
test infra_scratch_is_isolated_and_cleaned ... ok
test result: ok. 1 passed; 0 failed; 0 ignored
```

Non-zero ignored-case count when executed: 1. Default `cargo test -p orion-test-support --test infra_harness` reports 1 ignored.

No secrets in stdout/evidence. Scratch table dropped; object stored under `run/<RUN_ID>/harness/`. No KVM, Mega checkout, or shared global state.

## Review closure

2026-09-12 Codex `codex exec --skip-git-repo-check -s read-only` session `01a09611-cc35-7110-9584-7a3e71b7c501` (model gpt-5.6-terra) gave **PASS**. No open P0/P1 findings.
