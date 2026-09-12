#!/usr/bin/env bash
set -euo pipefail
# shellcheck source=common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/common.sh"

FAIL_AFTER=""
if [[ "${1:-}" == "--fail-after" ]]; then
  FAIL_AFTER="${2:-}"
  shift 2 || true
fi

load_env_test
derived_names
begin_deadline
export RUN_ID ORION_TEST_PG_DB ORION_TEST_S3_BUCKET
if namespace_occupied; then
  verify_ownership
fi

case "${FAIL_AFTER}" in
  postgres)
    compose_up postgres
    wait_for_service_healthy postgres
    echo "injected failure after postgres" >&2
    exit 1
    ;;
  bucket)
    compose_up postgres rustfs rustfs-init
    wait_for_service_healthy postgres
    wait_for_service_healthy rustfs
    wait_for_service_healthy rustfs-init
    echo "injected failure after bucket" >&2
    exit 1
    ;;
  "")
    ;;
  *)
    echo "unknown --fail-after ${FAIL_AFTER}" >&2
    exit 1
    ;;
esac

compose_up postgres rustfs rustfs-init
wait_for_service_healthy postgres
wait_for_service_healthy rustfs
wait_for_service_healthy rustfs-init
write_manifest
echo "setup complete: ${MANIFEST_FILE}"
