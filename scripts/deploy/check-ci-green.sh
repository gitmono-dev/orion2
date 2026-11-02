#!/usr/bin/env bash
set -euo pipefail
umask 077

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
SHA_PATTERN='^[0-9a-f]{40}$'

fail() {
  printf 'CI run selection rejected\n' >&2
  exit 2
}

validate_sha() {
  [[ "$1" =~ ${SHA_PATTERN} ]] || fail
}

select_run() {
  local sha="$1" response="$2" matches run_id
  matches="$(jq -ce --arg sha "${sha}" '[.workflow_runs[]? | select(.head_sha == $sha and .head_branch == "main" and .event == "push" and .name == "orion2 CI")]' <<< "${response}")" || fail
  [[ "$(jq -r 'length' <<< "${matches}")" == "1" ]] || fail
  run_id="$(jq -er '.[0].id | select(type == "number" and . > 0 and (floor == .))' <<< "${matches}")" || fail
  [[ "${run_id}" =~ ^[1-9][0-9]*$ ]] || fail
  printf '%s\n' "${run_id}"
}

selection_case() {
  local expected_rc="$1" expected_id="$2" response="$3" actual rc
  set +e
  actual="$(select_run "${FIXTURE_SHA}" "${response}" 2>/dev/null)"
  rc=$?
  set -e
  [[ "${rc}" == "${expected_rc}" ]] || fail
  if [[ "${expected_rc}" == "0" ]]; then
    [[ "${actual}" == "${expected_id}" ]] || fail
  fi
  FIXTURES=$((FIXTURES + 1))
}

invalid_sha_case() {
  local value="$1" rc
  set +e
  (validate_sha "${value}") >/dev/null 2>&1
  rc=$?
  set -e
  [[ "${rc}" == "2" ]] || fail
  FIXTURES=$((FIXTURES + 1))
}

self_test_selection() {
  FIXTURES=0
  FIXTURE_SHA="0123456789abcdef0123456789abcdef01234567"
  local other_sha="fedcba9876543210fedcba9876543210fedcba98"
  local valid="{\"id\":4242,\"head_sha\":\"${FIXTURE_SHA}\",\"head_branch\":\"main\",\"event\":\"push\",\"name\":\"orion2 CI\"}"
  selection_case 0 4242 "{\"workflow_runs\":[${valid}]}"
  selection_case 0 4242 "{\"workflow_runs\":[{\"id\":1,\"head_sha\":\"${other_sha}\",\"head_branch\":\"main\",\"event\":\"push\",\"name\":\"orion2 CI\"},${valid}]}"
  selection_case 2 '' "{\"workflow_runs\":[${valid/${FIXTURE_SHA}/${other_sha}}]}"
  selection_case 2 '' '{"workflow_runs":[{"id":1,"head_sha":"'"${FIXTURE_SHA}"'","head_branch":"other","event":"push","name":"orion2 CI"}]}'
  selection_case 2 '' '{"workflow_runs":[{"id":1,"head_sha":"'"${FIXTURE_SHA}"'","head_branch":"main","event":"workflow_dispatch","name":"orion2 CI"}]}'
  selection_case 2 '' '{"workflow_runs":[{"id":1,"head_sha":"'"${FIXTURE_SHA}"'","head_branch":"main","event":"push","name":"other CI"}]}'
  selection_case 2 '' '{"workflow_runs":[]}'
  selection_case 2 '' "{\"workflow_runs\":[${valid},${valid/4242/4243}]}"
  selection_case 2 '' '{"workflow_runs":[{"id":0,"head_sha":"'"${FIXTURE_SHA}"'","head_branch":"main","event":"push","name":"orion2 CI"}]}'
  selection_case 2 '' '{"workflow_runs":[{"id":"4242","head_sha":"'"${FIXTURE_SHA}"'","head_branch":"main","event":"push","name":"orion2 CI"}]}'
  selection_case 2 '' '{"workflow_runs":[{"id":1.5,"head_sha":"'"${FIXTURE_SHA}"'","head_branch":"main","event":"push","name":"orion2 CI"}]}'
  selection_case 2 '' '{not-json}'
  invalid_sha_case ''
  invalid_sha_case 'abc'
  invalid_sha_case '0123456789ABCDEF0123456789ABCDEF01234567'
  invalid_sha_case 'gggggggggggggggggggggggggggggggggggggggg'
  (( FIXTURES == 16 )) || fail
  printf 'CI run selection fixtures ok: %d\n' "${FIXTURES}"
}

if [[ "${1:-}" == "--self-test" ]]; then
  [[ "$#" == "2" && "${2:-}" == "selection" ]] || fail
  self_test_selection
  exit 0
fi
[[ "$#" == "1" ]] || fail
SHA="$1"
validate_sha "${SHA}"
ENDPOINT="repos/gitmono-dev/orion2/actions/runs?head_sha=${SHA}&branch=main&event=push&per_page=2"
if ! RESPONSE="$(timeout 30 "${SCRIPT_DIR}/gh-as.sh" read -- api --method GET "${ENDPOINT}")"; then
  fail
fi
select_run "${SHA}" "${RESPONSE}"
