# Backup repository test fixtures

These checks cover a local repository protocol with small synthetic byte members.
They do not create database dumps or copy Orion, Mega, or mega2 data. The fixture
is not a production backup, a separate failure domain, or a storage access policy.

The implementation and offline fixtures are
[`local_backup_repository.py`](../../scripts/test-infra/local_backup_repository.py)
and [`test_local_backup_repository.py`](../../scripts/test-infra/test_local_backup_repository.py).
The local integration aggregate runs the fixtures through
[`run-integration.sh`](../../scripts/ci/run-integration.sh). The related plan
card is [PRD-32](../plan/plan-20261030-production-rollout.md#task-prd-32-本地合成备份完成协议与保留).

## Fixture contract

Each test RUN_ID gets a new temporary repository root. A manifest records the
RUN_ID, backup ID, cadence, UTC creation time, synthetic source watermark, schema
version, key ID, and the exact member names, sizes, and SHA-256 digests. Members
and manifest are written and checked before the `.complete` marker is atomically
published. Readers require the marker digest and recheck the complete member set
and every member checksum. Interrupted, modified, or extra files are not accepted
as complete backups.

Pruning keeps the newest seven daily and four weekly complete fixtures. It only
removes valid complete records under the current RUN_ID root; incomplete
directories and neighboring RUN_IDs remain untouched. The retained key ID set
is derived from the remaining manifests. These are identifiers only: the fixture
does not create, encrypt with, or store key material.

The capacity guard compares available bytes with total synthetic member bytes
plus a 2 GiB reserve. Tests inject the available byte count, so they do not
allocate large files. Temporary repositories are removed when each fixture exits.

This test scope is narrower than a usable backup/restore system. Body generation,
database consistency, source identities, and restoration are separate work; the
plan records the current boundary and remaining cards.

## Test-only source identities

The local integration runner creates one PostgreSQL role and one RustFS user for
its RUN_ID. The PostgreSQL role can read a synthetic fixture row; its effective
privileges and rejected INSERT, UPDATE, and DDL statements are checked. The
RustFS policy is read back and must allow only GET and LIST within the RUN_ID
prefix; signed PUT and DELETE requests must receive AccessDenied. The fixture
removes both identities and its objects before the test services are torn down.

These identities and policies exist only in temporary test services. They are
not production credentials or a deployment policy.
