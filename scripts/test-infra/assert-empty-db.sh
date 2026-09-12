#!/usr/bin/env bash
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/common.sh"

load_env_test
load_manifest
verify_ownership
count="$(compose exec -T postgres psql -U "${ORION_TEST_PG_USER}" -d "${ORION_TEST_PG_DB}" -Atc "SELECT count(*) FROM pg_tables WHERE schemaname = 'public';")"
if [[ "${count}" != "0" ]]; then
  echo "expected empty public schema, found ${count} tables" >&2
  exit 1
fi
echo "empty db confirmed: ${ORION_TEST_PG_DB}"
