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

select_run_record() {
  local sha="$1" response="$2" matches
  matches="$(jq -ce --arg sha "${sha}" '[.workflow_runs[]? | select(.head_sha == $sha and .head_branch == "main" and .event == "push" and .name == "orion2 CI")]' <<< "${response}")" || fail
  [[ "$(jq -r 'length' <<< "${matches}")" == "1" ]] || fail
  jq -ce '.[0]' <<< "${matches}" || fail
}

run_id() {
  local record="$1" id
  id="$(jq -er '.id | select(type == "number" and . > 0 and (floor == .))' <<< "${record}")" || fail
  [[ "${id}" =~ ^[1-9][0-9]*$ ]] || fail
  printf '%s\n' "${id}"
}

select_run() {
  local record
  record="$(select_run_record "$1" "$2")" || fail
  run_id "${record}"
}

check_verdict() {
  local sha="$1" record="$2"
  jq -e --arg sha "${sha}" '.head_sha == $sha and .head_branch == "main" and .event == "push" and .name == "orion2 CI" and .status == "completed" and .conclusion == "success"' <<< "${record}" >/dev/null || fail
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

verdict_case() {
  local expected_rc="$1" sha="$2" branch="$3" event="$4" status="$5" conclusion="$6"
  local conclusion_json record rc
  if [[ "${conclusion}" == "null" ]]; then
    conclusion_json=null
  else
    conclusion_json="\"${conclusion}\""
  fi
  record="{\"id\":4242,\"head_sha\":\"${sha}\",\"head_branch\":\"${branch}\",\"event\":\"${event}\",\"name\":\"orion2 CI\",\"status\":\"${status}\",\"conclusion\":${conclusion_json}}"
  set +e
  (check_verdict "${FIXTURE_SHA}" "${record}") >/dev/null 2>&1
  rc=$?
  set -e
  [[ "${rc}" == "${expected_rc}" ]] || fail
  VERDICT_FIXTURES=$((VERDICT_FIXTURES + 1))
}

self_test_verdict() {
  VERDICT_FIXTURES=0
  FIXTURE_SHA="0123456789abcdef0123456789abcdef01234567"
  local other_sha="fedcba9876543210fedcba9876543210fedcba98"
  verdict_case 0 "${FIXTURE_SHA}" main push completed success
  verdict_case 2 "${FIXTURE_SHA}" main push queued null
  verdict_case 2 "${FIXTURE_SHA}" main push in_progress null
  verdict_case 2 "${FIXTURE_SHA}" main push completed failure
  verdict_case 2 "${FIXTURE_SHA}" main push completed cancelled
  verdict_case 2 "${other_sha}" main push completed success
  verdict_case 2 "${FIXTURE_SHA}" other push completed success
  verdict_case 2 "${FIXTURE_SHA}" main workflow_dispatch completed success
  (( VERDICT_FIXTURES == 8 )) || fail
  printf 'CI run verdict fixtures ok: %d\n' "${VERDICT_FIXTURES}"
}

if [[ "${1:-}" == "--self-test" ]]; then
  case "${2:-}" in
    selection)
      [[ "$#" == "2" ]] || fail
      self_test_selection
      ;;
    verdict)
      [[ "$#" == "2" ]] || fail
      self_test_verdict
      ;;
    '')
      [[ "$#" == "1" ]] || fail
      self_test_selection
      self_test_verdict
      printf 'CI run self-tests ok: selection=16 verdict=8\n'
      ;;
    *)
      fail
      ;;
  esac
  exit 0
fi
[[ "$#" == "1" ]] || fail
SHA="$1"
validate_sha "${SHA}"
ENDPOINT="repos/gitmono-dev/orion2/actions/runs?head_sha=${SHA}&branch=main&event=push&per_page=2"
if ! RESPONSE="$(timeout 30 "${SCRIPT_DIR}/gh-as.sh" read -- api --method GET "${ENDPOINT}")"; then
  fail
fi
if ! RECORD="$(select_run_record "${SHA}" "${RESPONSE}")"; then
  fail
fi
check_verdict "${SHA}" "${RECORD}"
run_id "${RECORD}"
