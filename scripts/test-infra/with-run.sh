#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "${ROOT}"

if [[ -z "${RUN_ID:-}" ]]; then
  echo "RUN_ID is required and must be exported first" >&2
  exit 1
fi
if [[ ! "${RUN_ID}" =~ ^[a-z0-9][a-z0-9-]{0,48}$ ]]; then
  echo "RUN_ID is illegal: ${RUN_ID}" >&2
  exit 1
fi
if [[ "$#" -eq 0 ]]; then
  echo "usage: scripts/test-infra/with-run.sh <command> [args...]" >&2
  exit 1
fi
if ! docker info >/dev/null 2>&1; then
  echo "Docker is unavailable" >&2
  exit 1
fi
if [[ ! -f "${ROOT}/.env.test" ]]; then
  cp "${ROOT}/.env.test.example" "${ROOT}/.env.test"
fi

SCRIPTS="${ROOT}/scripts/test-infra"
RESULT=0
CLEANUP=0
cleanup() {
  set +e
  "${SCRIPTS}/teardown.sh"
  local teardown_rc=$?
  local manifest_dir="${ROOT}/.tmp/test-infra/${RUN_ID}"
  local directory_rc=0
  if [[ -d "${manifest_dir}/secrets" ]]; then
    rm -rf -- "${manifest_dir}/secrets"
  fi
  if [[ -d "${manifest_dir}" ]]; then
    rmdir -- "${manifest_dir}"
    directory_rc=$?
  fi
  "${SCRIPTS}/assert-cleaned.sh"
  local cleaned_rc=$?
  if [[ -e "${manifest_dir}" ]]; then
    directory_rc=1
  fi
  set -e
  if (( teardown_rc != 0 || directory_rc != 0 || cleaned_rc != 0 )); then
    CLEANUP=1
  fi
}
trap cleanup EXIT

set +e
(
  "${SCRIPTS}/setup.sh" && "${SCRIPTS}/check-ready.sh"
)
RESULT=$?
set -e
if (( RESULT == 0 )); then
  set +e
  (
    TIMEOUT="${ORION_TEST_WITH_RUN_TIMEOUT:-1800}"
    if [[ ! "${TIMEOUT}" =~ ^[1-9][0-9]*$ ]] || (( TIMEOUT > 3600 )); then
      echo "ORION_TEST_WITH_RUN_TIMEOUT must be 1..3600 seconds" >&2
      exit 2
    fi
    timeout --signal=KILL "${TIMEOUT}" "$@"
  )
  RESULT=$?
  set -e
fi

trap - EXIT
cleanup
if (( CLEANUP != 0 )); then
  echo "cleanup failure for RUN_ID=${RUN_ID}" >&2
  exit 1
fi
if (( RESULT != 0 )); then
  exit "${RESULT}"
fi
