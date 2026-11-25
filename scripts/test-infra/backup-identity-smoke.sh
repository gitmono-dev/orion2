#!/usr/bin/env bash
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/common.sh"

load_env_test
load_manifest
verify_ownership

POSTGRES_CONTAINER="${COMPOSE_PROJECT}-postgres-1"
STORAGE_CONTAINER="${COMPOSE_PROJECT}-rustfs-init-1"
WORK="$(mktemp -d "${MANIFEST_DIR}/backup-identities.XXXXXXXX")"
PGPASS_CONTAINER="/tmp/orion2-prd36-${RUN_ID}.pgpass"
STORAGE_TMP="/tmp/orion2-prd36-${RUN_ID}"
PG_ROLE="orion2_backup_$(printf '%s' "${RUN_ID}" | tr '-' '_')"
S3_USER="orion2-backup-${RUN_ID}"
POLICY_NAME="orion2-${RUN_ID}-backup-read"

cleanup() {
  local original=$? cleanup_status=0 remaining
  set +e
  if ! docker exec "${STORAGE_CONTAINER}" /usr/bin/rc --quiet rm \
    "rustfs/${ORION_TEST_S3_BUCKET}/${ORION_TEST_S3_PREFIX}/backup-source.txt" >/dev/null 2>&1; then
    echo "RustFS fixture object cleanup failed" >&2
    cleanup_status=1
  fi
  if ! docker exec "${STORAGE_CONTAINER}" /usr/bin/rc --quiet admin user rm rustfs "${S3_USER}" \
    >/dev/null 2>&1; then
    echo "RustFS fixture user cleanup failed" >&2
    cleanup_status=1
  fi
  if ! docker exec "${STORAGE_CONTAINER}" /usr/bin/rc --quiet admin policy rm rustfs "${POLICY_NAME}" \
    >/dev/null 2>&1; then
    echo "RustFS fixture policy cleanup failed" >&2
    cleanup_status=1
  fi
  if ! docker exec "${STORAGE_CONTAINER}" /usr/bin/rc --quiet alias remove backup-reader \
    >/dev/null 2>&1; then
    echo "RustFS fixture alias cleanup failed" >&2
    cleanup_status=1
  fi
  if docker exec "${STORAGE_CONTAINER}" /usr/bin/rc --quiet admin user info rustfs "${S3_USER}" \
    >/dev/null 2>&1; then
    echo "RustFS fixture user remains after cleanup" >&2
    cleanup_status=1
  fi
  if docker exec "${STORAGE_CONTAINER}" /usr/bin/rc --quiet admin policy info rustfs "${POLICY_NAME}" \
    >/dev/null 2>&1; then
    echo "RustFS fixture policy remains after cleanup" >&2
    cleanup_status=1
  fi
  if docker exec "${STORAGE_CONTAINER}" /usr/bin/rc --quiet ls \
    "rustfs/${ORION_TEST_S3_BUCKET}/${ORION_TEST_S3_PREFIX}/" 2>/dev/null | grep -q 'backup-source.txt'; then
    echo "RustFS fixture object remains after cleanup" >&2
    cleanup_status=1
  fi
  local postgres_cleanup_output
  postgres_cleanup_output="$(docker exec --user 0 "${POSTGRES_CONTAINER}" /bin/sh -ec \
    "rm -f '${PGPASS_CONTAINER}'; psql -U '${ORION_TEST_PG_USER}' -d '${ORION_TEST_PG_DB}' -v ON_ERROR_STOP=1 -c 'DROP SCHEMA IF EXISTS backup_fixture CASCADE' -c 'REVOKE ALL PRIVILEGES ON DATABASE \"${ORION_TEST_PG_DB}\" FROM \"${PG_ROLE}\"' -c 'DROP ROLE IF EXISTS ${PG_ROLE}' -c 'GRANT TEMP ON DATABASE \"${ORION_TEST_PG_DB}\" TO PUBLIC'" 2>&1)"
  if (( $? != 0 )); then
    echo "PostgreSQL fixture role/schema cleanup failed: ${postgres_cleanup_output}" >&2
    cleanup_status=1
  fi
  remaining="$(docker exec --user 0 "${POSTGRES_CONTAINER}" psql -U "${ORION_TEST_PG_USER}" \
    -d "${ORION_TEST_PG_DB}" -At -c "SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname='${PG_ROLE}') OR EXISTS (SELECT 1 FROM pg_namespace WHERE nspname='backup_fixture')" 2>/dev/null)"
  if [[ "${remaining}" != "f" ]]; then
    echo "PostgreSQL fixture role/schema remains after cleanup" >&2
    cleanup_status=1
  fi
  docker exec --user 0 "${POSTGRES_CONTAINER}" /bin/sh -c "rm -f '${PGPASS_CONTAINER}'" >/dev/null 2>&1
  if ! docker exec --user 0 "${STORAGE_CONTAINER}" /bin/sh -c \
    "rm -f '${STORAGE_TMP}-reader-secret' '${STORAGE_TMP}-policy.json' '${STORAGE_TMP}-source.txt'" \
    >/dev/null 2>&1; then
    echo "RustFS fixture temporary-file cleanup failed" >&2
    cleanup_status=1
  fi
  rm -rf -- "${WORK}"
  if (( cleanup_status != 0 && original == 0 )); then original=1; fi
  exit "${original}"
}
trap cleanup EXIT

python3 - "${WORK}" "${RUN_ID}" "${ORION_TEST_PG_DB}" "${ORION_TEST_S3_BUCKET}" "${ORION_TEST_S3_PREFIX}" <<'PY'
from pathlib import Path
import json
import secrets
import sys

work = Path(sys.argv[1])
run_id, database, bucket, prefix = sys.argv[2:]
pg_role = "orion2_backup_" + run_id.replace("-", "_")
object_user = "orion2-backup-" + run_id
password = secrets.token_hex(32)
secret = secrets.token_hex(32)
policy_name = "orion2-" + run_id + "-backup-read"
for name, value in (("pg-role", pg_role), ("s3-user", object_user), ("policy-name", policy_name)):
    (work / name).write_text(value, encoding="ascii")
(work / "pgpass").write_text(f"127.0.0.1:5432:{database}:{pg_role}:{password}\n", encoding="ascii")
(work / "s3-secret").write_text(secret, encoding="ascii")
(work / "pg-bootstrap.sql").write_text(
    "REVOKE TEMP ON DATABASE \"" + database + "\" FROM PUBLIC;\n"
    "CREATE ROLE \"" + pg_role + "\" LOGIN PASSWORD '" + password + "';\n"
    "GRANT CONNECT ON DATABASE \"" + database + "\" TO \"" + pg_role + "\";\n"
    "CREATE SCHEMA backup_fixture;\n"
    "CREATE TABLE backup_fixture.source_rows (payload text NOT NULL);\n"
    "INSERT INTO backup_fixture.source_rows VALUES ('synthetic-prd36-row');\n"
    "REVOKE ALL ON SCHEMA backup_fixture FROM PUBLIC;\n"
    "GRANT USAGE ON SCHEMA backup_fixture TO \"" + pg_role + "\";\n"
    "REVOKE ALL ON TABLE backup_fixture.source_rows FROM PUBLIC;\n"
    "GRANT SELECT ON TABLE backup_fixture.source_rows TO \"" + pg_role + "\";\n",
    encoding="ascii",
)
policy = {
    "Version": "2012-10-17",
    "Statement": [
        {
            "Sid": "BackupReadObjects",
            "Effect": "Allow",
            "Action": ["s3:GetObject"],
            "Resource": [f"arn:aws:s3:::{bucket}/{prefix}/*"],
        },
        {
            "Sid": "BackupListRunPrefix",
            "Effect": "Allow",
            "Action": ["s3:ListBucket"],
            "Resource": [f"arn:aws:s3:::{bucket}"],
            "Condition": {"StringLike": {"s3:prefix": f"{prefix}/*"}},
        },
    ],
}
(work / "policy.json").write_text(json.dumps(policy, sort_keys=True, separators=(",", ":")) + "\n", encoding="ascii")
(work / "backup-source.txt").write_bytes(b"synthetic prd36 backup source\n")
for path in work.iterdir():
    path.chmod(0o600)
PY

PG_ROLE="$(cat "${WORK}/pg-role")"
S3_USER="$(cat "${WORK}/s3-user")"
POLICY_NAME="$(cat "${WORK}/policy-name")"
cp "${WORK}/pgpass" "${WORK}/pgpass.copy"
chmod 0600 "${WORK}/pgpass.copy"
docker cp "${WORK}/pgpass.copy" "${POSTGRES_CONTAINER}:${PGPASS_CONTAINER}" >/dev/null
docker exec --user 0 "${POSTGRES_CONTAINER}" /bin/sh -ec \
  "chown postgres:postgres '${PGPASS_CONTAINER}'; chmod 0600 '${PGPASS_CONTAINER}'"
docker exec -i "${POSTGRES_CONTAINER}" psql -U "${ORION_TEST_PG_USER}" \
  -d "${ORION_TEST_PG_DB}" -v ON_ERROR_STOP=1 < "${WORK}/pg-bootstrap.sql" >/dev/null

pg_role_exec() {
  docker exec --user postgres -e "PGPASSFILE=${PGPASS_CONTAINER}" "${POSTGRES_CONTAINER}" \
    psql -h 127.0.0.1 -p 5432 -U "${PG_ROLE}" -d "${ORION_TEST_PG_DB}" \
    -v ON_ERROR_STOP=1 -v VERBOSITY=verbose "$@"
}

snapshot="$(pg_role_exec -At -c "SELECT concat_ws('|', r.rolsuper, r.rolcreatedb, r.rolcreaterole, r.rolreplication, r.rolbypassrls, (r.oid = d.datdba), has_database_privilege(current_user, current_database(), 'CONNECT'), has_database_privilege(current_user, current_database(), 'CREATE'), has_database_privilege(current_user, current_database(), 'TEMP'), has_schema_privilege(current_user, 'backup_fixture', 'USAGE'), has_schema_privilege(current_user, 'backup_fixture', 'CREATE'), has_table_privilege(current_user, 'backup_fixture.source_rows', 'SELECT'), has_table_privilege(current_user, 'backup_fixture.source_rows', 'INSERT'), has_table_privilege(current_user, 'backup_fixture.source_rows', 'UPDATE'), has_table_privilege(current_user, 'backup_fixture.source_rows', 'DELETE'), has_table_privilege(current_user, 'backup_fixture.source_rows', 'TRUNCATE'), has_table_privilege(current_user, 'backup_fixture.source_rows', 'REFERENCES'), has_table_privilege(current_user, 'backup_fixture.source_rows', 'TRIGGER'), NOT EXISTS (SELECT 1 FROM pg_auth_members m WHERE m.member = r.oid)) FROM pg_roles r CROSS JOIN pg_database d WHERE r.rolname = current_user AND d.datname = current_database()" | tr -d '\r')"
expected_snapshot="f|f|f|f|f|f|t|f|f|t|f|t|f|f|f|f|f|f|t"
if [[ "${snapshot}" != "${expected_snapshot}" ]]; then
  echo "PostgreSQL backup role privilege snapshot mismatch" >&2
  exit 1
fi
if [[ "$(pg_role_exec -At -c 'SELECT payload FROM backup_fixture.source_rows' | tr -d '\r')" != "synthetic-prd36-row" ]]; then
  echo "PostgreSQL backup role could not read its synthetic source row" >&2
  exit 1
fi

expect_pg_denied() {
  local label="$1" statement="$2" output="${WORK}/${1}.out" rc=0
  if pg_role_exec -c "${statement}" >"${output}" 2>&1; then
    echo "PostgreSQL backup role unexpectedly passed ${label}" >&2
    exit 1
  else
    rc=$?
  fi
  if (( rc == 0 )) || ! grep -Eq 'ERROR: *42501:' "${output}"; then
    echo "PostgreSQL ${label} did not fail with SQLSTATE 42501" >&2
    exit 1
  fi
}
expect_pg_denied insert "INSERT INTO backup_fixture.source_rows VALUES ('denied')"
expect_pg_denied update "UPDATE backup_fixture.source_rows SET payload = 'denied'"
expect_pg_denied ddl "CREATE TABLE backup_fixture.denied_ddl (id integer)"

# Reuse the existing RUN_ID-scoped RustFS admin alias without copying its credentials.
docker cp "${WORK}/s3-secret" "${STORAGE_CONTAINER}:${STORAGE_TMP}-reader-secret" >/dev/null
docker cp "${WORK}/policy.json" "${STORAGE_CONTAINER}:${STORAGE_TMP}-policy.json" >/dev/null
docker cp "${WORK}/backup-source.txt" "${STORAGE_CONTAINER}:${STORAGE_TMP}-source.txt" >/dev/null
docker exec --user 0 "${STORAGE_CONTAINER}" /bin/sh -ec \
  "chown rc:rc '${STORAGE_TMP}-reader-secret' '${STORAGE_TMP}-policy.json' '${STORAGE_TMP}-source.txt'; chmod 0600 '${STORAGE_TMP}-reader-secret'; chmod 0644 '${STORAGE_TMP}-policy.json' '${STORAGE_TMP}-source.txt'"
cat >"${WORK}/rustfs-setup.sh" <<'SH'
#!/bin/sh
set -eu
test "$PRD36_USER" != "$ORION_TEST_S3_ACCESS_KEY_ID"
/usr/bin/rc cp "${PRD36_TMP}-source.txt" "rustfs/${PRD36_BUCKET}/${PRD36_PREFIX}/backup-source.txt"
/usr/bin/rc admin policy create rustfs "$PRD36_POLICY" "${PRD36_TMP}-policy.json"
/usr/bin/rc admin user add rustfs "$PRD36_USER" "$(cat "${PRD36_TMP}-reader-secret")"
/usr/bin/rc admin policy attach rustfs "$PRD36_POLICY" --user "$PRD36_USER"
/usr/bin/rc alias set backup-reader http://rustfs:9000 "$PRD36_USER" "$(cat "${PRD36_TMP}-reader-secret")"
SH
if ! docker exec -i \
  -e "PRD36_TMP=${STORAGE_TMP}" \
  -e "PRD36_USER=${S3_USER}" \
  -e "PRD36_POLICY=${POLICY_NAME}" \
  -e "PRD36_BUCKET=${ORION_TEST_S3_BUCKET}" \
  -e "PRD36_PREFIX=${ORION_TEST_S3_PREFIX}" \
  "${STORAGE_CONTAINER}" /bin/sh -s <"${WORK}/rustfs-setup.sh" \
  >"${WORK}/rustfs-setup.log" 2>&1; then
  python3 - "${WORK}/rustfs-setup.log" "${WORK}/s3-secret" "${ENV_FILE}" <<'PY'
from pathlib import Path
import sys

log_path, generated_secret_path, env_path = map(Path, sys.argv[1:])
log = log_path.read_text(encoding="utf-8", errors="replace")
secrets = [generated_secret_path.read_text(encoding="ascii")]
for line in env_path.read_text(encoding="utf-8").splitlines():
    if line.startswith("ORION_TEST_S3_SECRET_ACCESS_KEY="):
        secrets.append(line.split("=", 1)[1].strip().strip("\"'"))
for secret in secrets:
    if secret:
        log = log.replace(secret, "[redacted]")
print(log, end="")
PY
  echo "RustFS source identity setup failed" >&2
  exit 1
fi

docker exec "${STORAGE_CONTAINER}" /usr/bin/rc admin policy info --json rustfs "${POLICY_NAME}" \
  >"${WORK}/policy-readback.json"
python3 - "${WORK}/policy.json" "${WORK}/policy-readback.json" <<'PY'
import json
import sys
from pathlib import Path

expected = json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
actual = json.loads(Path(sys.argv[2]).read_text(encoding="utf-8"))

def find_policy(value):
    if isinstance(value, dict):
        if value.get("Version") == "2012-10-17" and isinstance(value.get("Statement"), list):
            return value
        for child in value.values():
            found = find_policy(child)
            if found is not None:
                return found
    elif isinstance(value, list):
        for child in value:
            found = find_policy(child)
            if found is not None:
                return found
    return None

readback = find_policy(actual)
if readback != expected:
    print("expected policy:", json.dumps(expected, sort_keys=True))
    print("read-back policy:", json.dumps(readback, sort_keys=True))
    raise SystemExit("RustFS policy read-back differs from the GET/LIST-only RUN_ID policy")
PY

OBJECT="${ORION_TEST_S3_BUCKET}/${ORION_TEST_S3_PREFIX}/backup-source.txt"
docker exec "${STORAGE_CONTAINER}" /usr/bin/rc ls "backup-reader/${ORION_TEST_S3_BUCKET}/${ORION_TEST_S3_PREFIX}/" \
  >"${WORK}/object-list.txt"
if ! grep -Eq 'backup-source\.txt' "${WORK}/object-list.txt"; then
  echo "RustFS backup identity could not list its RUN_ID prefix" >&2
  exit 1
fi
docker exec "${STORAGE_CONTAINER}" /usr/bin/rc cat "backup-reader/${OBJECT}" \
  >"${WORK}/object-read.txt"
if ! cmp -s "${WORK}/backup-source.txt" "${WORK}/object-read.txt"; then
  echo "RustFS backup identity could not read the synthetic source object" >&2
  exit 1
fi

expect_s3_denied() {
  local label="$1" command="$2" output="${WORK}/${1}.out" rc=0
  if docker exec "${STORAGE_CONTAINER}" /bin/sh -ec "${command}" >"${output}" 2>&1; then
    echo "RustFS backup identity unexpectedly passed ${label}" >&2
    exit 1
  else
    rc=$?
  fi
  if (( rc == 0 )) || ! grep -Eiq 'AccessDenied|Access Denied|access denied|not authorized|forbidden' "${output}"; then
    echo "RustFS ${label} did not fail with AccessDenied" >&2
    exit 1
  fi
}
expect_s3_denied put \
  "printf 'denied\\n' | /usr/bin/rc pipe 'backup-reader/${ORION_TEST_S3_BUCKET}/${ORION_TEST_S3_PREFIX}/denied-put.txt'"
expect_s3_denied delete \
  "/usr/bin/rc rm 'backup-reader/${OBJECT}'"
docker exec "${STORAGE_CONTAINER}" /usr/bin/rc cat "backup-reader/${OBJECT}" \
  >"${WORK}/object-read-after-denials.txt"
if ! cmp -s "${WORK}/backup-source.txt" "${WORK}/object-read-after-denials.txt"; then
  echo "RustFS denied mutation changed the synthetic source object" >&2
  exit 1
fi

echo "PostgreSQL privilege snapshot: superuser=false, createdb=false, createrole=false, replication=false, bypassrls=false, db-owner=false, connect=true, database-create=false, temp=false, schema-usage=true, schema-create=false, table-select=true, other-table-privileges=false, role-memberships=false"
echo "RustFS policy snapshot: GET on ${ORION_TEST_S3_BUCKET}/${ORION_TEST_S3_PREFIX}/*; LIST on ${ORION_TEST_S3_BUCKET} where s3:prefix=${ORION_TEST_S3_PREFIX}/*; PUT/DELETE denied"
echo "backup source identities ok: postgres_role=${PG_ROLE} object_user=${S3_USER} run_id=${RUN_ID}"
