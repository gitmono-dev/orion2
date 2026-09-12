#!/usr/bin/env bash
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/common.sh"

if [[ -z "${RUN_ID:-}" ]]; then
  echo "RUN_ID is required" >&2
  exit 1
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SCRIPTS="${ROOT}/scripts/test-infra"
BASE_RUN_ID="${RUN_ID}"
RUN_A="${BASE_RUN_ID}-a"
RUN_B="${BASE_RUN_ID}-b"

refuse_existing() {
  local id="$1"
  if [[ -n "$(docker ps -a --filter "label=orion2.test.run_id=${id}" --format '{{.ID}}')" ||
        -n "$(docker volume ls --filter "label=orion2.test.run_id=${id}" --format '{{.Name}}')" ||
        -n "$(docker network ls --filter "label=orion2.test.run_id=${id}" --format '{{.ID}}')" ]]; then
    echo "refusing to reuse existing namespace ${id}" >&2
    exit 1
  fi
}

with_run() {
  local id="$1"
  shift
  RUN_ID="${id}" "$@"
}

cleanup() {
  RUN_ID="${RUN_A}" "${SCRIPTS}/teardown.sh" || true
  RUN_ID="${RUN_B}" "${SCRIPTS}/teardown.sh" || true
}
trap cleanup EXIT INT TERM

refuse_existing "${RUN_A}"
refuse_existing "${RUN_B}"

insert_sentinel() {
  local id="$1"
  RUN_ID="${id}"
  load_env_test
  derived_names
  load_manifest
  compose exec -T postgres psql -U "${ORION_TEST_PG_USER}" -d "${ORION_TEST_PG_DB}" -c "CREATE TABLE orion_sentinel (id text PRIMARY KEY); INSERT INTO orion_sentinel VALUES ('${id}');"
  compose exec -T rustfs-init /bin/sh -c "printf 'sentinel-${id}\n' | mc pipe rustfs/${ORION_TEST_S3_BUCKET}/${ORION_TEST_S3_PREFIX}/sentinel.txt"
}

read_sentinel() {
  local id="$1"
  RUN_ID="${id}"
  load_env_test
  derived_names
  load_manifest
  local db_val object_val
  db_val="$(compose exec -T postgres psql -U "${ORION_TEST_PG_USER}" -d "${ORION_TEST_PG_DB}" -Atc "SELECT id FROM orion_sentinel;")"
  object_val="$(compose exec -T rustfs-init /bin/sh -c "mc cat rustfs/${ORION_TEST_S3_BUCKET}/${ORION_TEST_S3_PREFIX}/sentinel.txt" | tr -d '\r')"
  [[ "${db_val}" == "${id}" ]]
  [[ "${object_val}" == "sentinel-${id}" ]]
}

with_run "${RUN_A}" "${SCRIPTS}/setup.sh"
with_run "${RUN_A}" "${SCRIPTS}/check-ready.sh"
with_run "${RUN_A}" "${SCRIPTS}/init-bucket.sh"
with_run "${RUN_A}" "${SCRIPTS}/assert-empty-db.sh"
insert_sentinel "${RUN_A}"

with_run "${RUN_B}" "${SCRIPTS}/setup.sh"
with_run "${RUN_B}" "${SCRIPTS}/check-ready.sh"
with_run "${RUN_B}" "${SCRIPTS}/init-bucket.sh"
with_run "${RUN_B}" "${SCRIPTS}/assert-empty-db.sh"
insert_sentinel "${RUN_B}"

with_run "${RUN_A}" "${SCRIPTS}/teardown.sh"
read_sentinel "${RUN_B}"

with_run "${RUN_A}" "${SCRIPTS}/setup.sh"
with_run "${RUN_A}" "${SCRIPTS}/check-ready.sh"
with_run "${RUN_A}" "${SCRIPTS}/init-bucket.sh"
with_run "${RUN_A}" "${SCRIPTS}/assert-empty-db.sh"
with_run "${RUN_A}" "${SCRIPTS}/object-roundtrip.sh"

set +e
with_run "${RUN_A}" "${SCRIPTS}/teardown.sh"
with_run "${RUN_A}" "${SCRIPTS}/setup.sh" --fail-after postgres
pg_status=$?
set -e
if [[ "${pg_status}" -eq 0 ]]; then
  echo "expected setup --fail-after postgres to fail" >&2
  exit 1
fi
with_run "${RUN_A}" "${SCRIPTS}/teardown.sh"
with_run "${RUN_A}" "${SCRIPTS}/assert-cleaned.sh"
read_sentinel "${RUN_B}"

set +e
with_run "${RUN_A}" "${SCRIPTS}/setup.sh" --fail-after bucket
bucket_status=$?
set -e
if [[ "${bucket_status}" -eq 0 ]]; then
  echo "expected setup --fail-after bucket to fail" >&2
  exit 1
fi
with_run "${RUN_A}" "${SCRIPTS}/teardown.sh"
with_run "${RUN_A}" "${SCRIPTS}/assert-cleaned.sh"
read_sentinel "${RUN_B}"

with_run "${RUN_B}" "${SCRIPTS}/teardown.sh"
with_run "${RUN_A}" "${SCRIPTS}/assert-cleaned.sh"
with_run "${RUN_B}" "${SCRIPTS}/assert-cleaned.sh"
trap - EXIT
echo "isolation-test passed"
