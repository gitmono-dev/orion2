#!/usr/bin/env bash
set -euo pipefail
umask 077

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
OLD_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
SHA_PATTERN='^[0-9a-f]{40}$'

fail() {
  printf 'release pin rotation rejected\n' >&2
  exit 2
}

offline_fixtures() {
  local work expected before
  work="$(mktemp -d "${SCRIPT_DIR}/../../target/tmp/prd86-rotate.XXXXXX")"
  work="$(cd "${work}" && pwd)"
  trap "rm -rf -- '${work}'" EXIT
  mkdir -p "${work}/old/scripts/deploy" "${work}/new/scripts/deploy" "${work}/caller"
  cp "${SCRIPT_DIR}/rotate-release-pin.sh" "${work}/old/scripts/deploy/rotate-release-pin.sh"
  cp "${SCRIPT_DIR}/rotate-release-pin.sh" "${work}/new/scripts/deploy/rotate-release-pin.sh"
  expected=0123456789abcdef0123456789abcdef01234567
  cat > "${work}/old/scripts/deploy/gh-as.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
printf '%s|%s\n' "${BASH_SOURCE[0]}" "$*" >> "${FIXTURE_CALLS}"
case "${1:-}" in
  read)
    [[ -z "${ORION_RELEASE_VARIABLE_TOKEN_FD:-}" && -z "${ORION_RELEASE_DISPATCH_TOKEN_FD:-}" ]] || exit 81
    printf '%s\n' "${FIXTURE_EXPECTED_SHA}"
    ;;
  variable)
    [[ -z "${ORION_RELEASE_READ_TOKEN_FD:-}" && -z "${ORION_RELEASE_DISPATCH_TOKEN_FD:-}" ]] || exit 82
    ;;
esac
SH
  cat > "${work}/old/scripts/deploy/check-ci-green.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
[[ -z "${ORION_RELEASE_VARIABLE_TOKEN_FD:-}" && -z "${ORION_RELEASE_DISPATCH_TOKEN_FD:-}" ]] || exit 83
printf '%s|%s\n' "${BASH_SOURCE[0]}" "$*" >> "${FIXTURE_CALLS}"
SH
  cat > "${work}/new/scripts/deploy/gh-as.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
: > "${FIXTURE_CANARY}"
exit 99
SH
  chmod 0755 "${work}/old/scripts/deploy/"*.sh "${work}/new/scripts/deploy/"*.sh
  : > "${work}/calls"
  export FIXTURE_CALLS="${work}/calls"
  export FIXTURE_EXPECTED_SHA="${expected}"
  export FIXTURE_CANARY="${work}/candidate-called"
  export ORION_RELEASE_READ_TOKEN_FD=4 ORION_RELEASE_VARIABLE_TOKEN_FD=5 ORION_RELEASE_DISPATCH_TOKEN_FD=6
  before="$(cd "${work}/caller" && pwd)"
  (
    cd "${work}/caller"
    "${work}/old/scripts/deploy/rotate-release-pin.sh" --new-root "${work}/new" --expected-new-sha "${expected}" --pin-name ORION_PIN_TOOL_SHA
    [[ "$(pwd)" == "${before}" ]]
  )
  mapfile -t calls < "${work}/calls"
  (( ${#calls[@]} == 3 )) || fail
  [[ "${calls[0]}" == "${work}/old/scripts/deploy/check-ci-green.sh|${expected}" ]] || fail
  [[ "${calls[1]}" == "${work}/old/scripts/deploy/gh-as.sh|variable -- variable set ORION_PIN_TOOL_SHA --env production --body ${expected}" ]] || fail
  [[ "${calls[2]}" == "${work}/old/scripts/deploy/gh-as.sh|read -- variable get ORION_PIN_TOOL_SHA --env production" ]] || fail
  [[ ! -e "${FIXTURE_CANARY}" ]] || fail
  : > "${work}/calls"
  if (cd "${work}/caller" && "${work}/new/scripts/deploy/rotate-release-pin.sh" --new-root "${work}/new" --expected-new-sha "${expected}" --pin-name ORION_PIN_TOOL_SHA) >/dev/null 2>&1; then
    fail
  fi
  [[ ! -s "${work}/calls" && ! -e "${FIXTURE_CANARY}" ]] || fail
  if "${work}/old/scripts/deploy/rotate-release-pin.sh" --new-root relative --expected-new-sha "${expected}" --pin-name ORION_PIN_TOOL_SHA >/dev/null 2>&1; then
    fail
  fi
  if "${work}/old/scripts/deploy/rotate-release-pin.sh" --new-root "${work}/new" --expected-new-sha invalid --pin-name ORION_PIN_TOOL_SHA >/dev/null 2>&1; then
    fail
  fi
  if "${work}/old/scripts/deploy/rotate-release-pin.sh" --new-root "${work}/new" --expected-new-sha "${expected}" --pin-name OTHER_SHA >/dev/null 2>&1; then
    fail
  fi
  [[ ! -s "${work}/calls" && ! -e "${FIXTURE_CANARY}" ]] || fail
  printf 'release pin rotation offline fixtures ok: 5\n'
}

if [[ "${1:-}" == "--offline-fixtures" ]]; then
  (( $# == 1 )) || fail
  offline_fixtures
  exit 0
fi
(( $# == 6 )) || fail
[[ "$1" == "--new-root" && "$3" == "--expected-new-sha" && "$5" == "--pin-name" ]] || fail
NEW_ROOT="$2"
EXPECTED_NEW_SHA="$4"
PIN_NAME="$6"
[[ "${NEW_ROOT}" == /* && "${NEW_ROOT}" != "/" && -d "${NEW_ROOT}" && ! -L "${NEW_ROOT}" ]] || fail
[[ "${NEW_ROOT}" != "${OLD_ROOT}" ]] || fail
[[ "${EXPECTED_NEW_SHA}" =~ ${SHA_PATTERN} ]] || fail
[[ "${PIN_NAME}" == "ORION_PIN_TOOL_SHA" ]] || fail
GH_AS="${OLD_ROOT}/scripts/deploy/gh-as.sh"
CI_GREEN="${OLD_ROOT}/scripts/deploy/check-ci-green.sh"
[[ -x "${GH_AS}" && -x "${CI_GREEN}" ]] || fail
env -u ORION_RELEASE_VARIABLE_TOKEN_FD -u ORION_RELEASE_DISPATCH_TOKEN_FD timeout 30 "${CI_GREEN}" "${EXPECTED_NEW_SHA}" >/dev/null || fail
env -u ORION_RELEASE_READ_TOKEN_FD -u ORION_RELEASE_DISPATCH_TOKEN_FD timeout 30 "${GH_AS}" variable -- variable set "${PIN_NAME}" --env production --body "${EXPECTED_NEW_SHA}" || fail
REGISTERED_SHA="$(env -u ORION_RELEASE_VARIABLE_TOKEN_FD -u ORION_RELEASE_DISPATCH_TOKEN_FD timeout 30 "${GH_AS}" read -- variable get "${PIN_NAME}" --env production)" || fail
[[ "${REGISTERED_SHA}" == "${EXPECTED_NEW_SHA}" ]] || fail
