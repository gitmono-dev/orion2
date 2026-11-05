#!/usr/bin/env bash
set -euo pipefail
umask 077

SHA_PATTERN='^[0-9a-f]{40}$'

fail() {
  printf 'release root check rejected\n' >&2
  exit 2
}

check_permissions() {
  local root="$1" expected_owner="$2" q owner
  [[ "${expected_owner}" =~ ^[0-9]+$ ]] || fail
  [[ "${root}" == /* && "${root}" != "/" && -d "${root}" && ! -L "${root}" ]] || fail
  q="${root}"
  while :; do
    [[ "${q:0:1}" == "/" && -d "${q}" && ! -L "${q}" ]] || fail
    owner="$(stat -c '%u' "${q}")"
    [[ "${owner}" == "0" || "${owner}" == "${expected_owner}" ]] || fail
    [[ -z "$(find "${q}" -maxdepth 0 -perm /022)" ]] || fail
    if [[ "${q}" == "/" ]]; then
      break
    fi
    q="$(dirname "${q}")"
  done
}

case "${1:-}" in
  --check-pin-path)
    (( $# == 6 )) || fail
    [[ "$3" == "--expected-owner" && "$5" == "--caller-root" ]] || fail
    ROOT="$2"
    EXPECTED_OWNER="$4"
    CALLER_ROOT="$6"
    [[ "${CALLER_ROOT}" == /* && -d "${CALLER_ROOT}" && ! -L "${CALLER_ROOT}" ]] || fail
    [[ "${ROOT}" != "${CALLER_ROOT}" ]] || fail
    check_permissions "${ROOT}" "${EXPECTED_OWNER}"
    ;;
  --check-root)
    (( $# == 4 || $# == 6 )) || fail
    [[ "$3" == "--expected-head" ]] || fail
    ROOT="$2"
    EXPECTED_HEAD="$4"
    EXPECTED_OWNER=0
    if (( $# == 6 )); then
      [[ "$5" == "--expected-owner" ]] || fail
      EXPECTED_OWNER="$6"
    fi
    [[ "${EXPECTED_HEAD}" =~ ${SHA_PATTERN} ]] || fail
    check_permissions "${ROOT}" "${EXPECTED_OWNER}"
    [[ -z "$(cd "${ROOT}" && libra status --short)" ]] || fail
    ! (cd "${ROOT}" && libra symbolic-ref HEAD >/dev/null 2>&1) || fail
    ACTUAL_HEAD="$(cd "${ROOT}" && libra rev-parse HEAD)" || fail
    [[ "${ACTUAL_HEAD}" == "${EXPECTED_HEAD}" ]] || fail
    ;;
  *)
    fail
    ;;
esac
