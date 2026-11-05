#!/usr/bin/env bash
set -euo pipefail
umask 077

fail() {
  printf 'gh-as invocation rejected\n' >&2
  exit 2
}

ROLE="${1:-}"
[[ "${ROLE}" == "read" || "${ROLE}" == "dispatch" || "${ROLE}" == "variable" ]] || fail
shift
[[ "${1:-}" == "--" ]] || fail
shift
(( $# > 0 )) || fail

SHA_PATTERN='^[0-9a-f]{40}$'
VARIABLE_NAME_PATTERN='^(ORION_CANDIDATE_SHA|OPERATIONS_SOURCE_SHA|OPERATIONS_RELEASE_HEAD_SHA|ORION_IMAGE_RESOLVER_TOOL_SHA|ORION_OPERATIONS_RESOLVER_TOOL_SHA|ORION_INSTALLER_BLOB_ID|ORION_GH_AS_SHA|ORION_CI_GREEN_SHA|ORION_PIN_TOOL_SHA)$'

check_variable_name() {
  [[ "$1" =~ ${VARIABLE_NAME_PATTERN} ]] || fail
}

check_dispatch() {
  local workflow="$1" name="$3" reference="$4" branch="$5"
  [[ "${workflow}" == "workflow" && "${reference}" == "--ref" && "${branch}" == "main" ]] || fail
  case "${name}" in
    release.yml)
      (( $# == 7 )) || fail
      [[ "$6" == "-f" && "$7" == candidate_sha=* && "${7#candidate_sha=}" =~ ${SHA_PATTERN} ]] || fail
      ;;
    operations-release.yml)
      (( $# == 9 )) || fail
      [[ "$6" == "-f" && "$7" == mode=* && "$8" == "-f" && "$9" == deployment_source_sha=* ]] || fail
      [[ "${7#mode=}" == "core" || "${7#mode=}" == "monitoring" || "${7#mode=}" == "control" || "${7#mode=}" == "backup" || "${7#mode=}" == "final" ]] || fail
      [[ "${9#deployment_source_sha=}" =~ ${SHA_PATTERN} ]] || fail
      ;;
    *)
      fail
      ;;
  esac
}

check_run_list() {
  (( $# == 2 )) && return 0
  (( $# == 8 )) || fail
  [[ "$3" == "--branch" && "$4" == "main" && "$5" == "--event" && "$6" == "push" && "$7" == "--limit" && "$8" == "2" ]] || fail
}

check_run_watch() {
  [[ "$3" =~ ^[1-9][0-9]*$ ]] || fail
  shift 3
  while (( $# > 0 )); do
    case "$1" in
      --exit-status)
        shift
        ;;
      --interval)
        (( $# == 2 )) || fail
        [[ "$2" =~ ^[1-9][0-9]*$ ]] || fail
        (( $2 <= 60 )) || fail
        shift 2
        ;;
      *)
        fail
        ;;
    esac
  done
}

check_run_download() {
  (( $# == 7 )) || fail
  [[ "$3" =~ ^[1-9][0-9]*$ && "$4" == "--name" && "$6" == "--dir" ]] || fail
  [[ "$5" =~ ^[A-Za-z0-9._-]{1,128}$ && "$5" != ".." && "$7" == /* && "$7" != "/" ]] || fail
}

check_api() {
  (( $# == 4 )) || fail
  [[ "$2" == "--method" && "$3" == "GET" ]] || fail
  local endpoint="$4" prefix='repos/gitmono-dev/orion2/actions/runs?'
  [[ "${endpoint}" == "${prefix}"* ]] || fail
  local query="${endpoint#*\?}"
  [[ "${query}" != "${endpoint}" ]] || fail
  local -a parameters
  IFS='&' read -r -a parameters <<< "${query}"
  (( ${#parameters[@]} == 4 )) || fail
  local parameter
  for parameter in "${parameters[@]}"; do
    case "${parameter}" in
      head_sha=*)
        [[ "${parameter#head_sha=}" =~ ${SHA_PATTERN} ]] || fail
        ;;
      branch=main|event=push|per_page=2) ;;
      *)
        fail
        ;;
    esac
  done
}

case "${ROLE}:$1:${2-}" in
  dispatch:workflow:dispatch)
    check_dispatch "$@"
    ;;
  variable:variable:set)
    (( $# == 7 )) || fail
    check_variable_name "$3"
    [[ "$4" == "--env" && "$5" == "production" && "$6" == "--body" && "$7" =~ ${SHA_PATTERN} ]] || fail
    ;;
  read:variable:get)
    (( $# == 5 )) || fail
    check_variable_name "$3"
    [[ "$4" == "--env" && "$5" == "production" ]] || fail
    ;;
  read:run:list)
    check_run_list "$@"
    ;;
  read:run:watch)
    check_run_watch "$@"
    ;;
  read:run:download)
    check_run_download "$@"
    ;;
  read:api:--method)
    check_api "$@"
    ;;
  *)
    fail
    ;;
esac

for name in GH_TOKEN GITHUB_TOKEN GH_REPO GH_HOST GH_CONFIG_DIR; do
  [[ -v ${name} ]] && fail
done
case "${ROLE}" in
  read)
    fd_name=ORION_RELEASE_READ_TOKEN_FD
    other_names=(ORION_RELEASE_DISPATCH_TOKEN_FD ORION_RELEASE_VARIABLE_TOKEN_FD)
    ;;
  dispatch)
    fd_name=ORION_RELEASE_DISPATCH_TOKEN_FD
    other_names=(ORION_RELEASE_READ_TOKEN_FD ORION_RELEASE_VARIABLE_TOKEN_FD)
    ;;
  variable)
    fd_name=ORION_RELEASE_VARIABLE_TOKEN_FD
    other_names=(ORION_RELEASE_READ_TOKEN_FD ORION_RELEASE_DISPATCH_TOKEN_FD)
    ;;
esac
for other in "${other_names[@]}"; do
  [[ -z "${!other-}" ]] || fail
done
FD="${!fd_name-}"
[[ "${FD}" =~ ^[0-9]+$ ]] || fail
(( FD >= 3 )) || fail
FD_PATH="/proc/self/fd/${FD}"
[[ -f "${FD_PATH}" ]] || fail
IFS='|' read -r kind owner mode < <(stat -Lc '%F|%u|%a' "${FD_PATH}")
[[ "${kind}" == "regular file" && "${owner}" == "$(id -u)" && ( "${mode}" == "400" || "${mode}" == "600" ) ]] || fail
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
TOKEN="$(timeout 5 python3 "${SCRIPT_DIR}/pread-token.py" --fd "${FD}")"
(( ${#TOKEN} > 0 && ${#TOKEN} <= 16384 )) || fail
[[ "${TOKEN}" != *$'\n'* && "${TOKEN}" != *$'\r'* && "${TOKEN}" != *$'\t'* && "${TOKEN}" != *' '* ]] || fail
[[ "${TOKEN}" =~ ^[[:print:]]+$ ]] || fail

export GH_TOKEN="${TOKEN}"
export GH_REPO=gitmono-dev/orion2
export GH_HOST=github.com
export GH_CONFIG_DIR="${TMPDIR:-/tmp}/orion2-gh-as-${ROLE}-$$"
mkdir -p "${GH_CONFIG_DIR}"
exec gh "$@"
