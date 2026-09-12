#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "${ROOT}"
CASE_SECS="${ORION_BLACKBOX_CASE_SECS:-30}"
OVERALL_SECS="${ORION_BLACKBOX_OVERALL_SECS:-300}"
export ORION_BLACKBOX_CASE_SECS="${CASE_SECS}"

OUR_PID="$$"
CARGO_PID=""
TIMED_OUT=0
LOG="$(mktemp)"

fixture_pids() {
  pgrep -u "$(id -u)" -f '[/]pt01-blackbox-fixture' || true
}

collect_tree() {
  local pid="$1"
  local child
  if [[ -z "${pid}" ]] || [[ "${pid}" == "${OUR_PID}" ]]; then
    return 0
  fi
  printf '%s\n' "${pid}"
  for child in $(pgrep -P "${pid}" || true); do
    collect_tree "${child}"
  done
}

signal_pids() {
  local sig="$1"
  shift
  local pid
  for pid in "$@"; do
    if [[ -z "${pid}" ]] || [[ "${pid}" == "${OUR_PID}" ]]; then
      continue
    fi
    kill "-${sig}" "${pid}" 2>/dev/null || true
  done
}

signal_cargo_tree() {
  local sig="$1"
  local pid
  if [[ -z "${CARGO_PID}" ]]; then
    return 0
  fi
  mapfile -t pids < <(collect_tree "${CARGO_PID}" | awk 'NF' | sort -u)
  signal_pids "${sig}" "${pids[@]+"${pids[@]}"}"
}

signal_fixture_trees() {
  local sig="$1"
  local pid
  for pid in $(fixture_pids); do
    kill "-${sig}" -- "-${pid}" 2>/dev/null || kill "-${sig}" "${pid}" 2>/dev/null || true
  done
}

trees_alive() {
  if [[ -n "${CARGO_PID}" ]] && kill -0 "${CARGO_PID}" 2>/dev/null; then
    return 0
  fi
  if [[ -n "$(fixture_pids)" ]]; then
    return 0
  fi
  return 1
}

wait_until_gone() {
  local seconds="$1"
  local start="${SECONDS}"
  while (( SECONDS - start < seconds )); do
    if ! trees_alive; then
      return 0
    fi
    sleep 0.1
  done
  return 1
}

reap_process_trees() {
  if ! trees_alive; then
    return 0
  fi
  signal_cargo_tree TERM
  signal_fixture_trees TERM
  if ! wait_until_gone 5; then
    signal_cargo_tree KILL
    signal_fixture_trees KILL
  fi
  if [[ -n "${CARGO_PID}" ]]; then
    wait "${CARGO_PID}" 2>/dev/null || true
  fi
}

assert_no_residual() {
  local leftover
  leftover="$(fixture_pids)"
  if [[ -n "${leftover}" ]]; then
    echo "residual fixture process(es): ${leftover}" >&2
    return 1
  fi
}

assert_six_cases() {
  local log="$1"
  if [[ ! -s "${log}" ]]; then
    echo "black-box cargo output missing; zero-match is a failure" >&2
    return 1
  fi
  if grep -Eq '^running 0 tests' "${log}"; then
    echo "zero-match black-box run is a failure" >&2
    return 1
  fi
  if ! grep -Eq '^running 6 tests' "${log}"; then
    echo "expected exactly 6 black-box cases" >&2
    return 1
  fi
  if ! grep -Eq '^test result: ok\. 6 passed;' "${log}"; then
    echo "expected 6 passed; forbid false success" >&2
    return 1
  fi
}

cleanup() {
  reap_process_trees
  assert_no_residual
  rm -f "${LOG}"
}

trap cleanup EXIT

cargo test -p orion-test-support --test blackbox -- --nocapture --test-threads=1 \
  > >(tee "${LOG}") 2>&1 &
CARGO_PID="$!"

start="${SECONDS}"
while kill -0 "${CARGO_PID}" 2>/dev/null; do
  if (( SECONDS - start >= OVERALL_SECS )); then
    TIMED_OUT=1
    echo "black-box overall timeout (${OVERALL_SECS}s)" >&2
    break
  fi
  sleep 0.2
done

STATUS=0
if (( TIMED_OUT == 1 )); then
  STATUS=124
else
  set +e
  wait "${CARGO_PID}"
  STATUS=$?
  set -e
  CARGO_PID=""
  if ! assert_six_cases "${LOG}"; then
    STATUS=1
  fi
  if [[ -n "${RUN_ID:-}" && -f "${LOG}" ]]; then
    mkdir -p "${ROOT}/artifacts/pt01/${RUN_ID}"
    python3 "${ROOT}/scripts/ci/sanitize.py" --root "${ROOT}" < "${LOG}" \
      > "${ROOT}/artifacts/pt01/${RUN_ID}/blackbox.log"
  fi
fi

exit "${STATUS}"
