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

This test scope is narrower than a usable backup/restore system. Real database
and object payload generation, production source identities, and restoration
are separate work; the plan records the current boundary and remaining cards.

## Test-only source identities

The local integration runner creates one PostgreSQL role and one RustFS user for
its RUN_ID. The PostgreSQL role can read a synthetic fixture row; its effective
privileges and rejected INSERT, UPDATE, and DDL statements are checked. The
RustFS policy is read back and must allow only GET and LIST within the RUN_ID
prefix; signed PUT and DELETE requests must receive AccessDenied. The fixture
removes both identities and its objects before the test services are torn down.

These identities and policies exist only in temporary test services. They are
not production credentials or a deployment policy.

## Test-only PostgreSQL restore role lifecycle

[`restore-db-lifecycle-smoke.sh`](../../scripts/test-infra/restore-db-lifecycle-smoke.sh)
runs in the local integration runner's RUN_ID-scoped PostgreSQL service. It
creates synthetic source, neighbor, and target databases, then uses a
short-lived non-superuser admin to create the databases and restore/runtime
roles. A single synthetic row is exported with `pg_dump -Fc` and restored with
`pg_restore`. The restore role can connect to the target while restoring;
afterward, the target and restored table are owned by the test service
administrator, and the runtime role receives only `CONNECT` and `SELECT`. Write,
DDL, temporary table, and non-target database access are rejected. Both normal
cleanup and an injected setup failure remove the temporary roles, databases,
dump, and passfiles, then restore the original test-service `PUBLIC CONNECT`
ACLs.

This fixture checks only local recovery mechanics and synthetic data. It does
not consume the PRD-14 encrypted backup, connect to a real source database,
restore Mega/Mega2 data, or establish production recovery behavior. See
[PRD-62](../plan/plan-20261030-production-rollout.md#task-prd-62-run_id-本地-postgresql-恢复角色生命周期).

## Test-only isolated restore and RTO

[`restore-rto-smoke.py`](../../scripts/test-infra/restore-rto-smoke.py) builds
a temporary encrypted backup from a synthetic PostgreSQL dump and a 1 GiB
deterministic object. It verifies the tool version, `.complete` manifest digest,
member set, member checksums, and authenticated decryption before restoring to
a new RUN_ID-scoped database and RustFS prefix. The restored database row must
match the object key, byte count, SHA-256, watermark, and attempt sequences;
the object is read back and hashed before the local recovery time is recorded.

The source database and object are checked again to confirm they remain
unchanged. Success and injected failure cleanup remove only this fixture's
database names, object keys, temporary bundle, plaintext, and test key. This
measures local Compose recovery mechanics only; PRD-14's separate short-lived
key is not retained or reused, and the result does not claim a production RTO.
See [PRD-23](../plan/plan-20261030-production-rollout.md#task-prd-23-隔离恢复与-rto).

## Test-only freeze fence and watermarks

[`local_backup_freeze.py`](../../scripts/test-infra/local_backup_freeze.py) and
[`test_local_backup_freeze.py`](../../scripts/test-infra/test_local_backup_freeze.py)
exercise an in-memory freeze state machine keyed by RUN_ID. The fixture closes
write and janitor admission before draining already admitted synthetic work,
then records one database watermark and each attempt's last committed
sequence. A 1 GiB workload is represented by a byte count; no payload is
allocated or written. The integration runner executes this fixture locally.

This checks ordering and snapshot bookkeeping only. It does not stop Orion2 or
Mega2 services, connect to a database or object store, or provide a production
backup freeze operation.

## Test-only maintenance silence

[`local_backup_maintenance.py`](../../scripts/test-infra/local_backup_maintenance.py)
and [`test_local_backup_maintenance.py`](../../scripts/test-infra/test_local_backup_maintenance.py)
use a fake clock and two named synthetic alerts to verify a RUN_ID-scoped
silence that expires at its TTL. When the alert-service stub fails, the fixture
atomically replaces a temporary informational counter snapshot, records only a
fixed reason code, and still calls the synthetic backup callback. The
`ORION_TEST_SILENCE_SECONDS` override is accepted only in local smoke mode with
a valid RUN_ID and a value from 1 through 1200.

This fixture makes no network or systemd calls and does not modify deployment
files. It does not test Alertmanager or establish production backup behavior.
The integration runner executes it locally. See
[PRD-63](../plan/plan-20261030-production-rollout.md#task-prd-63-本地维护静默与告警失败继续备份).

## Test-only encrypted backup and successful unfreeze

[`local_encrypted_backup.py`](../../scripts/test-infra/local_encrypted_backup.py)
and [`test_local_encrypted_backup.py`](../../scripts/test-infra/test_local_encrypted_backup.py)
use only small synthetic database/object bytes from one matching freeze snapshot.
The fixture creates a random test key in a mode-`0600` temporary file, passes
only its file path to local OpenSSL, and removes the key directory when it exits.
It encrypts with AES-256-CTR and PBKDF2, then authenticates RUN_ID, member name,
salt, and ciphertext with an independent HMAC-SHA256 key. It publishes ciphertext
through the local repository protocol and verifies every member checksum and
decrypted readback before reopening the in-memory freeze fixture.

Invalid authentication, missing or modified `.complete`, member checksum
failure, or readback mismatch first keeps the PRD-14 fixture frozen and removes
the current partial backup. The PRD-61 failure-recovery wrapper then restores
that RUN_ID's listener/write/janitor admission and records one in-memory alert
with a fixed reason code. Other RUN_IDs and completed backups remain untouched.
The 1 GiB value remains a logical byte count; no large body is created. This is
a test fixture, not a production encryption, backup, or alerting implementation.
The local integration aggregate executes the fixture. See
[PRD-14](../plan/plan-20261030-production-rollout.md#task-prd-14-本地合成加密备份与成功解冻)
and [PRD-61](../plan/plan-20261030-production-rollout.md#task-prd-61-run_id-本地备份失败恢复与告警事件).
