# PT01-04V verification

Date: 2026-09-12
Owner: orion2 repository maintainer
Card: PT01-04V
Compatible baseline: `15a886c924bb9ec7c7c394bd7c5bd3e28275bff6` (PT01-04W evidence commit)
Source SHA: `8dc1bcc3f5b81aa36e9aea8afce942a379c993e0`

## Commands

### `cargo test -p orion-test-support --test fake_vm`

```
running 5 tests
test cleanup_releases_fake_resources ... ok
test create_and_status_are_seeded ... ok
test replace_failure_is_injected ... ok
test create_is_idempotent_for_the_same_name ... ok
test shutdown_failure_and_timeout ... ok
test result: ok. 5 passed; 0 failed; 0 ignored
```

Non-zero case count: 5. Fixed seed and virtual clock. Cleanup leaves `outstanding() == 0`. No QEMU/KVM.

## Review closure

2026-09-12 Codex `codex exec --skip-git-repo-check -s read-only` session `01a0961f-1da3-7043-b981-e1fa438d091e` (model gpt-5.6-terra) gave **PASS**. No open P0/P1 findings.
