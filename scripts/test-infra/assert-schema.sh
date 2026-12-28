#!/usr/bin/env bash
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/common.sh"

load_env_test
load_manifest
verify_ownership

psql_at() {
  compose exec -T postgres psql -U "${ORION_TEST_PG_USER}" -d "${ORION_TEST_PG_DB}" -Atc "$1" </dev/null
}

expected="$(printf '%s\n' \
  _sqlx_migrations \
  audit_events \
  build_attempts \
  build_log_cursors \
  ci_callback_outbox \
  cl_head_watermarks \
  dispatch_leases \
  environments \
  lifecycle_events \
  target_statuses \
  targets \
  tasks \
  vm_images \
  webhook_replay_events \
  worker_sessions | LC_ALL=C sort)"

actual="$(psql_at "SELECT tablename FROM pg_tables WHERE schemaname = 'public' ORDER BY tablename;")"
if [[ "${actual}" != "${expected}" ]]; then
  echo "schema table set mismatch" >&2
  echo "expected:" >&2
  printf '%s\n' "${expected}" >&2
  echo "actual:" >&2
  printf '%s\n' "${actual}" >&2
  exit 1
fi

forbidden="$(psql_at "SELECT count(*) FROM pg_tables WHERE schemaname = 'public' AND tablename IN ('orion_tasks','build_events','build_targets','target_build_status','target_state_histories','orion_vm_image');")"
if [[ "${forbidden}" != "0" ]]; then
  echo "forbidden Mega table names present: count=${forbidden}" >&2
  exit 1
fi

log_cols="$(psql_at "SELECT count(*) FROM information_schema.columns WHERE table_schema = 'public' AND column_name IN ('log_output','log_output_file','chunk','body');")"
if [[ "${log_cols}" != "0" ]]; then
  echo "log content columns must not exist, found ${log_cols}" >&2
  exit 1
fi

lease_fk="$(psql_at "SELECT count(*) FROM pg_constraint WHERE conname = 'build_attempts_lease_fk';")"
if [[ "${lease_fk}" != "1" ]]; then
  echo "missing named circular FK build_attempts_lease_fk" >&2
  exit 1
fi

object_key_check="$(psql_at "SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conname = 'vm_images_object_key_check';")"
if [[ "${object_key_check}" != *"substr(digest, 8)"* ]]; then
  echo "vm_images_object_key_check must use substr(digest, 8)" >&2
  echo "${object_key_check}" >&2
  exit 1
fi

migrations="$(psql_at "SELECT version FROM _sqlx_migrations ORDER BY version;")"
if [[ "${migrations}" != $'1\n2\n3\n4\n5\n6' ]]; then
  echo "expected sqlx migration versions 1, 2, 3, 4, 5, and 6, got: ${migrations}" >&2
  exit 1
fi

operation="$(psql_at "SELECT count(*) FROM information_schema.columns WHERE table_schema = 'public' AND table_name = 'tasks' AND column_name = 'operation' AND data_type = 'text' AND is_nullable = 'NO' AND column_default = quote_literal('build') || '::text';")"
if [[ "${operation}" != "1" ]]; then
  echo "missing non-null tasks.operation with build default" >&2
  exit 1
fi

protocol="$(psql_at "SELECT count(*) FROM information_schema.columns WHERE table_schema = 'public' AND table_name = 'worker_sessions' AND column_name = 'protocol';")"
if [[ "${protocol}" != "1" ]]; then
  echo "missing worker_sessions.protocol" >&2
  exit 1
fi

idx="$(psql_at "SELECT count(*) FROM pg_indexes WHERE schemaname = 'public' AND indexname = 'idx_lifecycle_events_type_created';")"
if [[ "${idx}" != "1" ]]; then
  echo "missing idx_lifecycle_events_type_created" >&2
  exit 1
fi

source_cols="$(psql_at "SELECT count(*) FROM information_schema.columns WHERE table_schema = 'public' AND table_name = 'tasks' AND column_name IN ('repo_path','commit_sha','cl_link','ref_name');")"
if [[ "${source_cols}" != "4" ]]; then
  echo "missing tasks source binding columns (expected 4, got ${source_cols})" >&2
  exit 1
fi

source_idx="$(psql_at "SELECT count(*) FROM pg_indexes WHERE schemaname = 'public' AND indexname IN ('idx_tasks_env_cl_created','idx_tasks_env_repo_commit_created');")"
if [[ "${source_idx}" != "2" ]]; then
  echo "missing tasks source binding indexes (expected 2, got ${source_idx})" >&2
  exit 1
fi

echo "schema v1+v2+v3+v4+v5 confirmed: ${ORION_TEST_PG_DB}"
