#!/usr/bin/env bash
set -euo pipefail
umask 077

fail() {
  printf 'release root check rejected\n' >&2
  exit 2
}

(( $# == 6 )) || fail
[[ "$1" == "--check-pin-path" && "$3" == "--expected-owner" && "$5" == "--caller-root" ]] || fail
ROOT="$2"
EXPECTED_OWNER="$4"
CALLER_ROOT="$6"
[[ "${EXPECTED_OWNER}" =~ ^[0-9]+$ ]] || fail
[[ "${ROOT}" == /* && "${ROOT}" != "/" && -d "${ROOT}" && ! -L "${ROOT}" ]] || fail
[[ "${CALLER_ROOT}" == /* && -d "${CALLER_ROOT}" && ! -L "${CALLER_ROOT}" ]] || fail
[[ "${ROOT}" != "${CALLER_ROOT}" ]] || fail

q="${ROOT}"
while :; do
  [[ "${q:0:1}" == "/" && -d "${q}" && ! -L "${q}" ]] || fail
  owner="$(stat -c '%u' "${q}")"
  [[ "${owner}" == "0" || "${owner}" == "${EXPECTED_OWNER}" ]] || fail
  [[ -z "$(find "${q}" -maxdepth 0 -perm /022)" ]] || fail
  if [[ "${q}" == "/" ]]; then
    break
  fi
  q="$(dirname "${q}")"
done
