#!/usr/bin/env bash
set -euo pipefail
umask 077

SHA_PATTERN='^[0-9a-f]{40}$'

fail() {
  printf 'release root check rejected\n' >&2
  exit 2
}

check_permissions() {
  local root="$1" expected_owner="$2" canonical q owner writable
  [[ "${expected_owner}" =~ ^[0-9]+$ ]] || fail
  [[ "${root}" == /* && "${root}" != "/" && -d "${root}" && ! -L "${root}" ]] || fail
  canonical="$(realpath -e -- "${root}")" || fail
  [[ "${root}" == "${canonical}" ]] || fail
  q="${root}"
  while :; do
    [[ "${q:0:1}" == "/" && -d "${q}" && ! -L "${q}" ]] || fail
    owner="$(stat -c '%u' -- "${q}")" || fail
    if [[ "${q}" == "${root}" ]]; then
      [[ "${owner}" == "${expected_owner}" ]] || fail
    else
      [[ "${owner}" == "0" || "${owner}" == "${expected_owner}" ]] || fail
    fi
    writable="$(find "${q}" -maxdepth 0 -perm /022)" || fail
    [[ -z "${writable}" ]] || fail
    if [[ "${q}" == "/" ]]; then
      break
    fi
    q="$(dirname -- "${q}")" || fail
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
    (cd "${ROOT}" && timeout --signal=TERM --kill-after=5s 30s libra status --quiet --exit-code --no-branch --untracked-files=all) || fail
    if (cd "${ROOT}" || exit 2; libra symbolic-ref -q HEAD >/dev/null 2>&1); then
      fail
    else
      # Quiet symbolic-ref returns 1 for a detached HEAD; other failures are errors.
      [[ "$?" == 1 ]] || fail
    fi
    ACTUAL_HEAD="$(cd "${ROOT}" && libra rev-parse HEAD)" || fail
    [[ "${ACTUAL_HEAD}" == "${EXPECTED_HEAD}" ]] || fail
    ;;
  *)
    fail
    ;;
esac
