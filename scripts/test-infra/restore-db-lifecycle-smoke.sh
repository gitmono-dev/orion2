#!/usr/bin/env bash
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/common.sh"

load_env_test
load_manifest
verify_ownership
derived_names
begin_deadline
export RUN_ID ORION_TEST_PG_DB ORION_TEST_PG_USER

FAILURE_PROBE=0
if [[ "${1:-}" == "--failure-probe" && "$#" == "1" ]]; then
  FAILURE_PROBE=1
elif (( $# != 0 )); then
  echo "unexpected restore lifecycle fixture argument" >&2
  exit 2
fi

POSTGRES_CONTAINER="${COMPOSE_PROJECT}-postgres-1"
SUFFIX="$(printf '%s' "${RUN_ID}" | tr -cd 'a-z0-9' | cut -c1-32)"
ADMIN_ROLE="orion2_ra_${SUFFIX}"
RESTORE_ROLE="orion2_rr_${SUFFIX}"
RUNTIME_ROLE="orion2_rt_${SUFFIX}"
SOURCE_DB="orion2_src_${SUFFIX}"
TARGET_DB="orion2_dst_${SUFFIX}"
NEIGHBOR_DB="orion2_nb_${SUFFIX}"
PG_TMP="/tmp/orion2-prd62-${SUFFIX}"
ADMIN_PASS_CONTAINER="${PG_TMP}/admin.pgpass"
RESTORE_PASS_CONTAINER="${PG_TMP}/restore.pgpass"
RUNTIME_PASS_CONTAINER="${PG_TMP}/runtime.pgpass"
DUMP_CONTAINER="${PG_TMP}/synthetic.dump"
WORK=""

CREATED_ADMIN=0
CREATED_SOURCE=0
CREATED_TARGET=0
CREATED_NEIGHBOR=0
ROLE_CLEANUP=0
ACL_CHANGED=0
ORIGINAL_BASE_CONNECT=""
ORIGINAL_POSTGRES_CONNECT=""
ORIGINAL_TEMPLATE1_CONNECT=""
CLEANUP_STATUS=0
CREATED_PG_TMP=0

super_psql() {
  docker exec -i --user postgres "${POSTGRES_CONTAINER}" \
    psql -X -U "${ORION_TEST_PG_USER}" -d postgres -v ON_ERROR_STOP=1 "$@"
}

save_password_file() {
  local role="$1" secret_path="$2" passfile_path="$3"
  python3 - "${role}" "${secret_path}" "${passfile_path}" <<'PY'
from pathlib import Path
import secrets
import sys

role, secret_name, passfile_name = sys.argv[1:]
secret = secrets.token_hex(32)
Path(secret_name).write_text(secret + "\n", encoding="ascii")
Path(passfile_name).write_text(f"127.0.0.1:5432:*:{role}:{secret}\n", encoding="ascii")
Path(secret_name).chmod(0o600)
Path(passfile_name).chmod(0o600)
PY
}

copy_passfile() {
  local source="$1" destination="$2"
  docker cp "${source}" "${POSTGRES_CONTAINER}:${destination}" >/dev/null
  docker exec --user 0 "${POSTGRES_CONTAINER}" chown postgres:postgres "${destination}"
  docker exec --user 0 "${POSTGRES_CONTAINER}" chmod 0600 "${destination}"
}

admin_psql() {
  docker exec -i --user postgres -e "PGPASSFILE=${ADMIN_PASS_CONTAINER}" "${POSTGRES_CONTAINER}" \
    psql -X -h 127.0.0.1 -U "${ADMIN_ROLE}" -v ON_ERROR_STOP=1 "$@"
}

role_psql() {
  local role="$1" passfile="$2"
  shift 2
  docker exec --user postgres -e "PGPASSFILE=${passfile}" "${POSTGRES_CONTAINER}" \
    psql -X -h 127.0.0.1 -U "${role}" -v ON_ERROR_STOP=1 "$@"
}

public_connect() {
  local database="$1"
  super_psql -At -c \
    "SELECT COALESCE(bool_or(a.privilege_type = 'CONNECT'), false) FROM pg_database d CROSS JOIN LATERAL aclexplode(COALESCE(d.datacl, acldefault('d', d.datdba))) a WHERE d.datname = '${database}' AND a.grantee = 0"
}

restore_public_connect() {
  local database="$1" original="$2"
  if [[ "${original}" == "t" ]]; then
    super_psql -c "GRANT CONNECT ON DATABASE \"${database}\" TO PUBLIC" >/dev/null
  else
    super_psql -c "REVOKE CONNECT ON DATABASE \"${database}\" FROM PUBLIC" >/dev/null
  fi
}

terminate_database_sessions() {
  local database="$1"
  super_psql -At -c \
    "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '${database}' AND pid <> pg_backend_pid()" \
    >/dev/null
}

verify_no_resources() {
  local residue
  residue="$(super_psql -At -c \
    "SELECT (EXISTS (SELECT 1 FROM pg_roles WHERE rolname IN ('${ADMIN_ROLE}', '${RESTORE_ROLE}', '${RUNTIME_ROLE}'))) OR (EXISTS (SELECT 1 FROM pg_database WHERE datname IN ('${SOURCE_DB}', '${TARGET_DB}', '${NEIGHBOR_DB}')))" \
    | tr -d '\r')"
  if [[ "${residue}" != "f" ]]; then
    echo "RUN_ID restore fixture left a role or database" >&2
    return 1
  fi
  if [[ "${CREATED_PG_TMP}" != "0" ]] || docker exec --user 0 "${POSTGRES_CONTAINER}" test -e "${PG_TMP}"; then
    echo "RUN_ID restore fixture left its container temporary directory" >&2
    return 1
  fi
  if [[ "$(public_connect "${ORION_TEST_PG_DB}")" != "${ORIGINAL_BASE_CONNECT}" \
    || "$(public_connect postgres)" != "${ORIGINAL_POSTGRES_CONNECT}" \
    || "$(public_connect template1)" != "${ORIGINAL_TEMPLATE1_CONNECT}" ]]; then
    echo "RUN_ID restore fixture did not restore original PUBLIC CONNECT ACLs" >&2
    return 1
  fi
}

cleanup_resources() {
  local cleanup_rc=0
  set +e
  if [[ "${ACL_CHANGED}" == "1" ]]; then
    local acl_rc=0
    restore_public_connect "${ORION_TEST_PG_DB}" "${ORIGINAL_BASE_CONNECT}" || acl_rc=1
    restore_public_connect postgres "${ORIGINAL_POSTGRES_CONNECT}" || acl_rc=1
    restore_public_connect template1 "${ORIGINAL_TEMPLATE1_CONNECT}" || acl_rc=1
    if (( acl_rc == 0 )); then ACL_CHANGED=0; else cleanup_rc=1; fi
  fi
  if [[ "${CREATED_TARGET}" == "1" ]]; then
    if terminate_database_sessions "${TARGET_DB}" \
      && super_psql -c "DROP DATABASE IF EXISTS \"${TARGET_DB}\"" >/dev/null; then
      CREATED_TARGET=0
    else
      cleanup_rc=1
    fi
  fi
  if [[ "${CREATED_SOURCE}" == "1" ]]; then
    if terminate_database_sessions "${SOURCE_DB}" \
      && super_psql -c "DROP DATABASE IF EXISTS \"${SOURCE_DB}\"" >/dev/null; then
      CREATED_SOURCE=0
    else
      cleanup_rc=1
    fi
  fi
  if [[ "${CREATED_NEIGHBOR}" == "1" ]]; then
    if terminate_database_sessions "${NEIGHBOR_DB}" \
      && super_psql -c "DROP DATABASE IF EXISTS \"${NEIGHBOR_DB}\"" >/dev/null; then
      CREATED_NEIGHBOR=0
    else
      cleanup_rc=1
    fi
  fi
  if [[ "${ROLE_CLEANUP}" == "1" ]]; then
    local role_rc=0
    super_psql -c "DROP ROLE IF EXISTS \"${RESTORE_ROLE}\"" >/dev/null || role_rc=1
    super_psql -c "DROP ROLE IF EXISTS \"${RUNTIME_ROLE}\"" >/dev/null || role_rc=1
    if [[ "${CREATED_ADMIN}" == "1" ]]; then
      super_psql -c "REVOKE CONNECT ON DATABASE postgres FROM \"${ADMIN_ROLE}\"" >/dev/null || role_rc=1
      super_psql -c "DROP ROLE IF EXISTS \"${ADMIN_ROLE}\"" >/dev/null || role_rc=1
    fi
    if (( role_rc == 0 )); then ROLE_CLEANUP=0; CREATED_ADMIN=0; else cleanup_rc=1; fi
  elif [[ "${CREATED_ADMIN}" == "1" ]]; then
    if super_psql -c "REVOKE CONNECT ON DATABASE postgres FROM \"${ADMIN_ROLE}\"" >/dev/null \
      && super_psql -c "DROP ROLE IF EXISTS \"${ADMIN_ROLE}\"" >/dev/null; then
      CREATED_ADMIN=0
    else
      cleanup_rc=1
    fi
  fi
  if [[ "${CREATED_PG_TMP}" == "1" ]]; then
    if docker exec --user 0 "${POSTGRES_CONTAINER}" rm -rf -- "${PG_TMP}" >/dev/null 2>&1; then
      CREATED_PG_TMP=0
    else
      cleanup_rc=1
    fi
  fi
  if [[ -n "${WORK}" ]]; then
    rm -rf -- "${WORK}" || cleanup_rc=1
    if [[ ! -e "${WORK}" ]]; then WORK=""; fi
  fi
  if (( cleanup_rc != 0 )); then
    CLEANUP_STATUS=1
  fi
  set -e
  return "${cleanup_rc}"
}

on_exit() {
  local original=$?
  trap - EXIT
  if ! cleanup_resources; then
    echo "RUN_ID restore fixture cleanup failed" >&2
    original=1
  fi
  if (( CLEANUP_STATUS != 0 )); then original=1; fi
  exit "${original}"
}
trap on_exit EXIT

check_no_name_collision() {
  local collision
  collision="$(super_psql -At -c \
    "SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname IN ('${ADMIN_ROLE}', '${RESTORE_ROLE}', '${RUNTIME_ROLE}')) OR EXISTS (SELECT 1 FROM pg_database WHERE datname IN ('${SOURCE_DB}', '${TARGET_DB}', '${NEIGHBOR_DB}'))" \
    | tr -d '\r')"
  if [[ "${collision}" != "f" ]]; then
    echo "RUN_ID restore fixture name collision; refusing to alter existing resources" >&2
    return 1
  fi
  if [[ -e "${PG_TMP}" ]]; then
    echo "RUN_ID restore fixture temporary path already exists; refusing to replace it" >&2
    return 1
  fi
}

create_admin_identity() {
  local admin_secret="${WORK}/admin.secret"
  local admin_passfile="${WORK}/admin.pgpass"
  local sql="${WORK}/create-admin.sql"
  save_password_file "${ADMIN_ROLE}" "${admin_secret}" "${admin_passfile}"
  python3 - "${ADMIN_ROLE}" "${admin_secret}" "${sql}" <<'PY'
from pathlib import Path
import sys

role, secret_path, sql_path = sys.argv[1:]
secret = Path(secret_path).read_text(encoding="ascii").strip()
Path(sql_path).write_text(
    f'CREATE ROLE "{role}" LOGIN CREATEDB CREATEROLE PASSWORD \'{secret}\';\n',
    encoding="ascii",
)
Path(sql_path).chmod(0o600)
PY
  super_psql < "${sql}" >/dev/null
  CREATED_ADMIN=1
  docker exec --user 0 "${POSTGRES_CONTAINER}" mkdir -m 0700 "${PG_TMP}"
  CREATED_PG_TMP=1
  docker exec --user 0 "${POSTGRES_CONTAINER}" chown postgres:postgres "${PG_TMP}"
  copy_passfile "${admin_passfile}" "${ADMIN_PASS_CONTAINER}"
}

create_work_dir() {
  WORK="$(mktemp -d "${MANIFEST_DIR}/restore-lifecycle.XXXXXXXX")"
  chmod 0700 "${WORK}"
}

create_restore_runtime_roles() {
  local restore_secret="${WORK}/restore.secret"
  local restore_passfile="${WORK}/restore.pgpass"
  local runtime_secret="${WORK}/runtime.secret"
  local runtime_passfile="${WORK}/runtime.pgpass"
  local sql="${WORK}/create-restore-roles.sql"
  save_password_file "${RESTORE_ROLE}" "${restore_secret}" "${restore_passfile}"
  save_password_file "${RUNTIME_ROLE}" "${runtime_secret}" "${runtime_passfile}"
  python3 - "${RESTORE_ROLE}" "${restore_secret}" "${RUNTIME_ROLE}" "${runtime_secret}" "${ADMIN_ROLE}" "${sql}" <<'PY'
from pathlib import Path
import sys

restore_role, restore_secret_path, runtime_role, runtime_secret_path, admin_role, sql_path = sys.argv[1:]
restore_secret = Path(restore_secret_path).read_text(encoding="ascii").strip()
runtime_secret = Path(runtime_secret_path).read_text(encoding="ascii").strip()
sql = (
    f'CREATE ROLE "{restore_role}" LOGIN PASSWORD \'{restore_secret}\';\n'
    f'CREATE ROLE "{runtime_role}" LOGIN PASSWORD \'{runtime_secret}\';\n'
    f'GRANT "{runtime_role}" TO "{restore_role}";\n'
    f'GRANT "{runtime_role}" TO "{admin_role}";\n'
)
Path(sql_path).write_text(sql, encoding="ascii")
Path(sql_path).chmod(0o600)
PY
  ROLE_CLEANUP=1
  admin_psql -d postgres < "${sql}" >/dev/null
  copy_passfile "${restore_passfile}" "${RESTORE_PASS_CONTAINER}"
  copy_passfile "${runtime_passfile}" "${RUNTIME_PASS_CONTAINER}"
}

create_database() {
  local database="$1"
  admin_psql -d postgres -c "CREATE DATABASE \"${database}\" OWNER \"${ADMIN_ROLE}\"" >/dev/null
  case "${database}" in
    "${SOURCE_DB}") CREATED_SOURCE=1 ;;
    "${TARGET_DB}") CREATED_TARGET=1 ;;
    "${NEIGHBOR_DB}") CREATED_NEIGHBOR=1 ;;
  esac
}

create_databases() {
  create_database "${SOURCE_DB}"
  create_database "${TARGET_DB}"
  create_database "${NEIGHBOR_DB}"
}

snapshot_and_restrict_connect() {
  ORIGINAL_BASE_CONNECT="$(public_connect "${ORION_TEST_PG_DB}")"
  ORIGINAL_POSTGRES_CONNECT="$(public_connect postgres)"
  ORIGINAL_TEMPLATE1_CONNECT="$(public_connect template1)"
  if [[ "${ORIGINAL_BASE_CONNECT}" != "t" && "${ORIGINAL_BASE_CONNECT}" != "f" \
    || "${ORIGINAL_POSTGRES_CONNECT}" != "t" && "${ORIGINAL_POSTGRES_CONNECT}" != "f" \
    || "${ORIGINAL_TEMPLATE1_CONNECT}" != "t" && "${ORIGINAL_TEMPLATE1_CONNECT}" != "f" ]]; then
    echo "could not snapshot original database PUBLIC CONNECT ACLs" >&2
    return 1
  fi
  ACL_CHANGED=1
  super_psql -c "GRANT CONNECT ON DATABASE postgres TO \"${ADMIN_ROLE}\"" >/dev/null
  super_psql \
    -c "REVOKE CONNECT ON DATABASE \"${ORION_TEST_PG_DB}\" FROM PUBLIC" \
    -c "REVOKE CONNECT ON DATABASE postgres FROM PUBLIC" \
    -c "REVOKE CONNECT ON DATABASE template1 FROM PUBLIC" \
    -c "REVOKE CONNECT ON DATABASE \"${SOURCE_DB}\" FROM PUBLIC" \
    -c "REVOKE CONNECT ON DATABASE \"${NEIGHBOR_DB}\" FROM PUBLIC" \
    -c "REVOKE CONNECT, TEMP ON DATABASE \"${TARGET_DB}\" FROM PUBLIC" >/dev/null
  admin_psql -d postgres \
    -c "GRANT CONNECT ON DATABASE \"${TARGET_DB}\" TO \"${ADMIN_ROLE}\"" \
    -c "GRANT CONNECT ON DATABASE \"${TARGET_DB}\" TO \"${RESTORE_ROLE}\"" \
    -c "GRANT CONNECT ON DATABASE \"${TARGET_DB}\" TO \"${RUNTIME_ROLE}\"" >/dev/null
  admin_psql -d "${TARGET_DB}" -c "GRANT CREATE ON SCHEMA public TO \"${RUNTIME_ROLE}\"" >/dev/null
}

assert_role_flags() {
  local expected actual
  expected="f|t|t|f|f"
  actual="$(super_psql -At -c \
    "SELECT concat_ws('|', rolsuper, rolcreaterole, rolcreatedb, rolreplication, rolbypassrls) FROM pg_roles WHERE rolname = '${ADMIN_ROLE}'" \
    | tr -d '\r')"
  if [[ "${actual}" != "${expected}" ]]; then
    echo "temporary restore admin role flags do not match least privilege" >&2
    return 1
  fi
  expected="f|f|f|f|f"
  for role in "${RESTORE_ROLE}" "${RUNTIME_ROLE}"; do
    actual="$(super_psql -At -c \
      "SELECT concat_ws('|', rolsuper, rolcreaterole, rolcreatedb, rolreplication, rolbypassrls) FROM pg_roles WHERE rolname = '${role}'" \
      | tr -d '\r')"
    if [[ "${actual}" != "${expected}" ]]; then
      echo "temporary ${role} role flags ${actual:-missing}, expected ${expected}" >&2
      return 1
    fi
  done
}

expect_connection_denied() {
  local role="$1" passfile="$2" database="$3" output="${WORK}/deny-${role}-${database}.out" rc=0
  if role_psql "${role}" "${passfile}" -d "${database}" -v VERBOSITY=verbose -At -c 'SELECT 1' \
    >"${output}" 2>&1; then
    echo "restore fixture role unexpectedly connected to ${database}" >&2
    return 1
  else
    rc=$?
  fi
  if (( rc == 0 )) || ! grep -qi 'permission denied for database' "${output}"; then
    local detail
    detail="$(tail -n 3 "${output}" | tr '\n' ' ' | sed 's/[[:space:]]\+/ /g')"
    echo "restore fixture did not reject ${role} on ${database} with a database ACL error: ${detail}" >&2
    return 1
  fi
}

expect_statement_denied() {
  local role="$1" passfile="$2" database="$3" statement="$4" label="$5"
  local output="${WORK}/deny-${label}.out" rc=0
  if role_psql "${role}" "${passfile}" -d "${database}" -v VERBOSITY=verbose -c "${statement}" \
    >"${output}" 2>&1; then
    echo "runtime role unexpectedly completed ${label}" >&2
    return 1
  else
    rc=$?
  fi
  if (( rc == 0 )) || ! grep -q '42501' "${output}"; then
    echo "runtime ${label} was not rejected with SQLSTATE 42501" >&2
    return 1
  fi
}

restore_synthetic_row() {
  admin_psql -d "${SOURCE_DB}" -c \
    'CREATE TABLE public.synthetic_restore_rows (id integer PRIMARY KEY, value text NOT NULL)' \
    -c "INSERT INTO public.synthetic_restore_rows VALUES (1, 'synthetic-prd62-row')" >/dev/null
  docker exec --user postgres -e "PGPASSFILE=${ADMIN_PASS_CONTAINER}" "${POSTGRES_CONTAINER}" \
    pg_dump -h 127.0.0.1 -U "${ADMIN_ROLE}" -Fc -f "${DUMP_CONTAINER}" "${SOURCE_DB}"
  docker exec --user 0 "${POSTGRES_CONTAINER}" chown postgres:postgres "${DUMP_CONTAINER}"
  docker exec --user 0 "${POSTGRES_CONTAINER}" chmod 0600 "${DUMP_CONTAINER}"

  role_psql "${RESTORE_ROLE}" "${RESTORE_PASS_CONTAINER}" -d "${TARGET_DB}" -At -c 'SELECT 1' >/dev/null
  docker exec --user postgres -e "PGPASSFILE=${RESTORE_PASS_CONTAINER}" "${POSTGRES_CONTAINER}" \
    pg_restore --exit-on-error --no-owner --no-acl --role "${RUNTIME_ROLE}" \
    -h 127.0.0.1 -U "${RESTORE_ROLE}" -d "${TARGET_DB}" "${DUMP_CONTAINER}"
  local restored owner
  restored="$(role_psql "${RUNTIME_ROLE}" "${RUNTIME_PASS_CONTAINER}" -d "${TARGET_DB}" -At \
    -c 'SELECT value FROM public.synthetic_restore_rows WHERE id = 1' | tr -d '\r')"
  if [[ "${restored}" != "synthetic-prd62-row" ]]; then
    echo "pg_restore did not reproduce the exact synthetic row" >&2
    return 1
  fi
  owner="$(role_psql "${RUNTIME_ROLE}" "${RUNTIME_PASS_CONTAINER}" -d "${TARGET_DB}" -At \
    -c "SELECT tableowner FROM pg_tables WHERE schemaname = 'public' AND tablename = 'synthetic_restore_rows'" \
    | tr -d '\r')"
  if [[ "${owner}" != "${RUNTIME_ROLE}" ]]; then
    echo "restored table is not owned by the runtime role" >&2
    return 1
  fi

  super_psql -d "${TARGET_DB}" \
    -c "ALTER TABLE public.synthetic_restore_rows OWNER TO \"${ORION_TEST_PG_USER}\"" \
    -c "REVOKE ALL PRIVILEGES ON TABLE public.synthetic_restore_rows FROM \"${RUNTIME_ROLE}\"" \
    -c "GRANT SELECT ON TABLE public.synthetic_restore_rows TO \"${RUNTIME_ROLE}\"" \
    -c "REVOKE CREATE ON SCHEMA public FROM PUBLIC" \
    -c "REVOKE CREATE ON SCHEMA public FROM \"${RUNTIME_ROLE}\"" >/dev/null
  super_psql \
    -c "ALTER DATABASE \"${TARGET_DB}\" OWNER TO \"${ORION_TEST_PG_USER}\"" \
    -c "REVOKE CONNECT ON DATABASE \"${TARGET_DB}\" FROM \"${ADMIN_ROLE}\"" \
    -c "REVOKE CONNECT ON DATABASE \"${TARGET_DB}\" FROM \"${RESTORE_ROLE}\"" >/dev/null
  owner="$(super_psql -d "${TARGET_DB}" -At -c \
    "SELECT tableowner FROM pg_tables WHERE schemaname = 'public' AND tablename = 'synthetic_restore_rows'" \
    | tr -d '\r')"
  if [[ "${owner}" != "${ORION_TEST_PG_USER}" ]]; then
    echo "restored table ownership was not transferred to the test administrator" >&2
    return 1
  fi

  for role_and_pass in "${RESTORE_ROLE}:${RESTORE_PASS_CONTAINER}" "${RUNTIME_ROLE}:${RUNTIME_PASS_CONTAINER}"; do
    local current_role="${role_and_pass%%:*}" current_pass="${role_and_pass#*:}"
    for database in "${ORION_TEST_PG_DB}" postgres template1 "${SOURCE_DB}" "${NEIGHBOR_DB}"; do
      expect_connection_denied "${current_role}" "${current_pass}" "${database}"
    done
  done

  expect_statement_denied "${RUNTIME_ROLE}" "${RUNTIME_PASS_CONTAINER}" "${TARGET_DB}" \
    "INSERT INTO public.synthetic_restore_rows VALUES (2, 'forbidden')" runtime-insert
  expect_statement_denied "${RUNTIME_ROLE}" "${RUNTIME_PASS_CONTAINER}" "${TARGET_DB}" \
    'CREATE TABLE public.runtime_forbidden (id integer)' runtime-ddl
  expect_statement_denied "${RUNTIME_ROLE}" "${RUNTIME_PASS_CONTAINER}" "${TARGET_DB}" \
    'CREATE TEMP TABLE runtime_forbidden (id integer)' runtime-temp

  admin_psql -d postgres \
    -c "REVOKE \"${RUNTIME_ROLE}\" FROM \"${RESTORE_ROLE}\"" \
    -c "REVOKE \"${RUNTIME_ROLE}\" FROM \"${ADMIN_ROLE}\"" \
    -c "DROP ROLE \"${RESTORE_ROLE}\"" \
    -c "DROP DATABASE \"${SOURCE_DB}\"" \
    -c "DROP DATABASE \"${NEIGHBOR_DB}\"" >/dev/null
  super_psql -c "REVOKE CONNECT ON DATABASE postgres FROM \"${ADMIN_ROLE}\"" \
    -c "DROP ROLE \"${ADMIN_ROLE}\"" >/dev/null
  CREATED_ADMIN=0
  CREATED_SOURCE=0
  CREATED_NEIGHBOR=0
  local role_residue
  role_residue="$(super_psql -At -c \
    "SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname IN ('${ADMIN_ROLE}', '${RESTORE_ROLE}'))" \
    | tr -d '\r')"
  if [[ "${role_residue}" != "f" ]]; then
    echo "short-lived restore admin or restore role remains after restoration" >&2
    return 1
  fi
  restored="$(role_psql "${RUNTIME_ROLE}" "${RUNTIME_PASS_CONTAINER}" -d "${TARGET_DB}" -At \
    -c 'SELECT value FROM public.synthetic_restore_rows WHERE id = 1' | tr -d '\r')"
  if [[ "${restored}" != "synthetic-prd62-row" ]]; then
    echo "runtime role lost access to the restored target" >&2
    return 1
  fi
  expect_connection_denied "${RUNTIME_ROLE}" "${RUNTIME_PASS_CONTAINER}" "${ORION_TEST_PG_DB}"
  expect_connection_denied "${RUNTIME_ROLE}" "${RUNTIME_PASS_CONTAINER}" postgres
  expect_connection_denied "${RUNTIME_ROLE}" "${RUNTIME_PASS_CONTAINER}" template1
}

check_no_name_collision
create_work_dir
ORIGINAL_BASE_CONNECT="$(public_connect "${ORION_TEST_PG_DB}")"
ORIGINAL_POSTGRES_CONNECT="$(public_connect postgres)"
ORIGINAL_TEMPLATE1_CONNECT="$(public_connect template1)"
if [[ "${ORIGINAL_BASE_CONNECT}" != "t" && "${ORIGINAL_BASE_CONNECT}" != "f" \
  || "${ORIGINAL_POSTGRES_CONNECT}" != "t" && "${ORIGINAL_POSTGRES_CONNECT}" != "f" \
  || "${ORIGINAL_TEMPLATE1_CONNECT}" != "t" && "${ORIGINAL_TEMPLATE1_CONNECT}" != "f" ]]; then
  echo "could not snapshot original database PUBLIC CONNECT ACLs" >&2
  exit 1
fi

create_admin_identity
create_databases
create_restore_runtime_roles
assert_role_flags
snapshot_and_restrict_connect
if (( FAILURE_PROBE == 1 )); then
  echo "injected setup failure after restore identities and empty target setup" >&2
  exit 97
fi
restore_synthetic_row

if ! cleanup_resources; then
  echo "RUN_ID restore lifecycle success-path cleanup failed" >&2
  exit 1
fi
if ! verify_no_resources; then
  exit 1
fi

set +e
"${BASH_SOURCE[0]}" --failure-probe
failure_rc=$?
set -e
if (( failure_rc != 97 )); then
  echo "injected setup failure or its cleanup returned an unexpected status" >&2
  exit 1
fi
if ! verify_no_resources; then
  exit 1
fi

echo "RUN_ID local restore DB lifecycle and failure cleanup passed"
