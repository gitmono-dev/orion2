# PT01-01 verification

Date: 2026-09-12
Owner: orion2 repository maintainer
Card: PT01-01
Compatible baseline (pre-card HEAD): `e88b5704ec8c4b34a5aa828fb4ec56625b2c60a2`
Source SHA: `0c2cdfdbf3687e53d22a54db3080e902049a4a34`

## Tool versions

| tool | version |
|---|---|
| rustc | 1.98.0 (88d9e12ae 2026-08-18), commit-hash `88d9e12ae178fab0fb5cc050a94da85685d449ea`, host `x86_64-unknown-linux-gnu` |
| cargo | 1.98.0 (797e8a9bc 2026-08-05) |
| rust-toolchain.toml | `channel = "1.98.0"` with `rustfmt` and `clippy` |
| python3 | 3.14.7 |
| libra | 0.22.18 |

## Commands

### `rustc --version --verbose`

```
rustc 1.98.0 (88d9e12ae 2026-08-18)
binary: rustc
commit-hash: 88d9e12ae178fab0fb5cc050a94da85685d449ea
commit-date: 2026-08-18
host: x86_64-unknown-linux-gnu
release: 1.98.0
LLVM version: 22.1.8
```

Result: pass. Pinned toolchain matches running compiler.

### `cargo fmt --all --check`

exit 0

### `cargo check --workspace`

```
Checking orion-contracts v0.1.0
Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.07s
```

Result: pass.

### `cargo test -p orion-contracts --test bootstrap`

```
running 10 tests
test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.06s
```

Non-zero case count: 10.

Cases:

- `schema_version_is_orion_v1`
- `schema_version_rejects_unknown_namespace_and_version`
- `error_envelope_json_roundtrip_has_no_secret_fields`
- `cargo_metadata_lists_only_orion_contracts`
- `manifests_have_no_mega_postgres_qlean_or_credentials`
- `rust_toolchain_pin_matches_running_compiler`
- `ignore_sync_passes_on_repository_files`
- `ignore_sync_fails_when_one_side_adds_a_rule`
- `ignore_sync_fails_when_order_or_exception_differs`
- `ignore_sync_fails_when_a_file_is_missing`

### `cargo metadata --no-deps --format-version 1`

Packages: `orion-contracts` only.

### `python3 scripts/check-ignore-sync.py`

exit 0. Effective rules of `.gitignore` and `.libraignore` match in original order, including escapes and `!` exceptions.

Bootstrap tests also prove:

- identical repository rules pass
- one-sided extra rule fails
- reordered rules fail
- missing `!` exception fails
- missing ignore file exits 2

### Libra ignore / keep cases

`libra check-ignore` (version 0.22.18):

Ignored as required:

- `target/`
- `.env.test`
- `.tmp/test-infra/`
- `artifacts/pt01/`
- `*.qcow2`

Not ignored / still trackable:

- `Cargo.lock`
- `.env.test.example`
- `crates/orion-contracts/fixtures/`
- `crates/orion-contracts/snapshots/`
- `docs/plan/evidence/pt01/`

Pending submit set at verification time (no secrets): `.gitignore`, `.libraignore`, `Cargo.lock`, `Cargo.toml`, `crates/`, `rust-toolchain.toml`, `scripts/`, plan status, and this evidence directory.

## Out-of-scope confirmation

No Mega path dependency, qlean, PostgreSQL client, or production credential is present in workspace manifests or `Cargo.lock`. User `README.md` was not modified.

## Review closure

2026-09-12 Codex `codex exec --skip-git-repo-check -s read-only` session `01a095d4-501e-7d83-82a1-0a85fedeb3c9` (model gpt-5.6-terra) gave **PASS**. No P0/P1 findings.
