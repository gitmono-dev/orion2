# PT01-02 verification

Date: 2026-09-12
Owner: orion2 repository maintainer
Card: PT01-02
Compatible baseline: `ccf345c97bab92acbb2e1b88ba69e8b8177c3523` (PT01-01 evidence commit)
Source SHA: `0dd46959ea37b151fb7c7d93bf2a392062d354b2`

Mega source pin: `docs/plan/evidence/pt01/PT01-02/source-baseline.md` (SHA-256 of read files; no Git revision).

## Commands

### `cargo test -p orion-contracts`

All crate tests, including bootstrap.

### `cargo test -p orion-contracts --test wire_fixtures`

```
running 4 tests
test result: ok. 4 passed; 0 failed; 0 ignored
```

Non-zero case count: 4.

### `cargo test -p orion-contracts --test schema_snapshot`

```
running 2 tests
test result: ok. 2 passed; 0 failed; 0 ignored
```

Non-zero case count: 2. Snapshots generated from the same Rust types via schemars / `openapi_v1()`.

### `cargo test -p orion-contracts --test rejection_cases`

```
running 6 tests
test result: ok. 6 passed; 0 failed; 0 ignored
```

Non-zero case count: 6. Covers malformed/unknown WS type, empty targets, illegal sequence/cursor, wrong iss/aud/scope, expired/nbf JWT, traversal object key, environment-boundary.

Inventory of 12 items each has owner `orion-contracts`, version 1, success fixture, rejection fixture, snapshot path, and owning test target. See `docs/api/orion-v1.md`.

No Mega path dependency, no production JWT signing key, no `/v2` compatibility claim.

## Review closure

2026-09-12 Codex `codex exec --skip-git-repo-check -s read-only` session `01a095e0-2cc2-73a3-8229-3c1316aaafb6` (model gpt-5.6-terra) gave **PASS**. No P0/P1 findings.
