# PT01-03 verification

Date: 2026-09-12
Owner: orion2 repository maintainer
Card: PT01-03
Compatible baseline: `1a22254a40bb73a2f0443a75d343d355117e2f5a` (PT01-02 evidence commit)
Source SHA: `ec1dbf067b9bea5a2142866c2b26079c420f33bd` (latest implementation; see commits.md)

## Tool versions

| tool | version |
|---|---|
| docker | 29.7.2 (a7dcaa6fdb) |
| docker compose | 5.5.1 |
| libra | 0.22.18 |

## Image digests actually used

- `postgres:15-alpine@sha256:fe0737ba566a2c5b2a28f34433c0a423261900ec17b9bf7ad115e1aae7e57f1b`
- `rustfs/rustfs@sha256:84ce557a0245a06a9aae5516f55ee0f007fca78d41df356f419306fdc0cb168c`
- `minio/mc:RELEASE.2025-04-16T18-13-26Z@sha256:aead63c77f9db9107f1696fb08ecb0faeda23729cde94b0f663edf4fe09728e3`

## Commands

Full PT01-03 procedure with `export RUN_ID="pt01-$(id -u)-$$"`:

- two passes of setup / check-ready / init-bucket / assert-empty-db / object-roundtrip / teardown / assert-cleaned
- `isolation-test.sh` (A/B sentinels, A teardown leaves B, rebuild A empty, `--fail-after postgres` and `--fail-after bucket` non-zero then A cleaned and B intact)
- final teardown / assert-cleaned

Result: `PT01_03_VERIFY_OK` then `PT01_03_FIX_OK` / `PT01_03_R3_OK` / `PT01_03_R4_OK` / `PT01_03_R5_OK` after Codex P1 fixes (signed PUT before unauth GET, RUN_ID prefix, no host-shell secrets, loopback-only manifest, 120s shared deadline, compose-project ownership before down, lowercase RUN_ID, compose-project leftover and prefix assertions).

Empty, illegal, and uppercase `RUN_ID` exit non-zero.

Unauthenticated GET of a previously signed object is not HTTP 200; unauthenticated PUT is not 200/201; signed create/put/get/delete succeeded. Fresh DB public schema table count 0. No credentials written to evidence or `endpoints.json`. Object prefix recorded in the manifest as `run/<RUN_ID>`. Manifest has no `internal_endpoint`.

`.env.test` is ignored by Libra (`libra check-ignore .env.test`). `.gitignore` and `.libraignore` remain identical; `python3 scripts/check-ignore-sync.py` exits 0.

## Review closure

2026-09-12 Codex `codex exec --skip-git-repo-check -s read-only` session `01a09609-ec96-7e62-ae04-1b5211c1a5d6` (model gpt-5.6-terra) gave **PASS**. No open P0/P1 findings.
