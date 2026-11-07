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

# After a write attempt, a failure cannot show which value is registered.
indeterminate() {
  printf 'release pin state indeterminate\n' >&2
  exit 3
}

validate_role_fds() {
  local read_fd="${ORION_RELEASE_READ_TOKEN_FD:-}"
  local variable_fd="${ORION_RELEASE_VARIABLE_TOKEN_FD:-}"
  local dispatch_fd="${ORION_RELEASE_DISPATCH_TOKEN_FD:-}"
  [[ "${read_fd}" =~ ^[1-9][0-9]{0,8}$ && "${variable_fd}" =~ ^[1-9][0-9]{0,8}$ ]] || fail
  (( read_fd >= 3 && variable_fd >= 3 && read_fd != variable_fd )) || fail
  if [[ -n "${dispatch_fd}" ]]; then
    [[ "${dispatch_fd}" =~ ^[1-9][0-9]{0,8}$ ]] || fail
    (( dispatch_fd >= 3 && dispatch_fd != read_fd && dispatch_fd != variable_fd )) || fail
  fi
}

# Close the other named role descriptors before starting each child.
run_role() (
  local role="$1" name fd
  local -a other_names
  shift
  case "${role}" in
    read) other_names=(ORION_RELEASE_VARIABLE_TOKEN_FD ORION_RELEASE_DISPATCH_TOKEN_FD) ;;
    variable) other_names=(ORION_RELEASE_READ_TOKEN_FD ORION_RELEASE_DISPATCH_TOKEN_FD) ;;
    *) fail ;;
  esac
  for name in "${other_names[@]}"; do
    fd="${!name-}"
    if [[ -n "${fd}" ]]; then
      exec {fd}<&- || fail
    fi
    unset "${name}"
  done
  timeout --signal=TERM --kill-after=5s 30s "$@"
)

offline_fixtures() {
  local work expected before fixture_read_fd fixture_variable_fd fixture_dispatch_fd fixture_real_timeout rc
  local -a timeout_calls
  work="$(mktemp -d "${SCRIPT_DIR}/../../target/tmp/prd86-rotate.XXXXXX")"
  work="$(cd "${work}" && pwd)"
  trap "rm -rf -- '${work}'" EXIT
  mkdir -p "${work}/old/scripts/deploy" "${work}/new/scripts/deploy" "${work}/caller"
  cp "${SCRIPT_DIR}/rotate-release-pin.sh" "${work}/old/scripts/deploy/rotate-release-pin.sh"
  cp "${SCRIPT_DIR}/rotate-release-pin.sh" "${work}/new/scripts/deploy/rotate-release-pin.sh"
  expected=0123456789abcdef0123456789abcdef01234567
  printf 'fixture\n' > "${work}/read-fd"
  printf 'fixture\n' > "${work}/variable-fd"
  printf 'fixture\n' > "${work}/dispatch-fd"
  exec {fixture_read_fd}< "${work}/read-fd"
  exec {fixture_variable_fd}< "${work}/variable-fd"
  exec {fixture_dispatch_fd}< "${work}/dispatch-fd"
  export FIXTURE_READ_FD="${fixture_read_fd}"
  export FIXTURE_VARIABLE_FD="${fixture_variable_fd}"
  export FIXTURE_DISPATCH_FD="${fixture_dispatch_fd}"
  export ORION_RELEASE_READ_TOKEN_FD="${fixture_read_fd}"
  export ORION_RELEASE_VARIABLE_TOKEN_FD="${fixture_variable_fd}"
  export ORION_RELEASE_DISPATCH_TOKEN_FD="${fixture_dispatch_fd}"
  fixture_real_timeout="$(command -v timeout)"
  export FIXTURE_REAL_TIMEOUT="${fixture_real_timeout}"
  export FIXTURE_TIMEOUT_CALLS="${work}/timeout-calls"
  mkdir -p "${work}/bin"
  cat > "${work}/bin/timeout" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
[[ "${1:-}" == --signal=TERM && "${2:-}" == --kill-after=5s && "${3:-}" == 30s ]] || exit 97
printf '%s\n' "${4:-}" >> "${FIXTURE_TIMEOUT_CALLS}"
if [[ "${FIXTURE_CI_SLOW:-}" == 1 && "${4:-}" == "${FIXTURE_CI_GREEN}" ]]; then
  shift 3
  exec "${FIXTURE_REAL_TIMEOUT}" --signal=TERM --kill-after=1s 0.1s "$@"
fi
exec "${FIXTURE_REAL_TIMEOUT}" "$@"
SH
  chmod 0755 "${work}/bin/timeout"
  export PATH="${work}/bin:${PATH}"
  export FIXTURE_CI_GREEN="${work}/old/scripts/deploy/check-ci-green.sh"
  : > "${FIXTURE_TIMEOUT_CALLS}"
  cat > "${work}/old/scripts/deploy/gh-as.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
printf '%s|%s\n' "${BASH_SOURCE[0]}" "$*" >> "${FIXTURE_CALLS}"
case "${1:-}" in
  read)
    [[ -z "${ORION_RELEASE_VARIABLE_TOKEN_FD:-}" && -z "${ORION_RELEASE_DISPATCH_TOKEN_FD:-}" ]] || exit 81
    [[ -e "/proc/self/fd/${FIXTURE_READ_FD}" && ! -e "/proc/self/fd/${FIXTURE_VARIABLE_FD}" && ! -e "/proc/self/fd/${FIXTURE_DISPATCH_FD}" ]] || exit 84
    if [[ -n "${FIXTURE_READ_RC:-}" ]]; then
      exit "${FIXTURE_READ_RC}"
    fi
    printf '%s\n' "${FIXTURE_EXPECTED_SHA}"
    ;;
  variable)
    [[ -z "${ORION_RELEASE_READ_TOKEN_FD:-}" && -z "${ORION_RELEASE_DISPATCH_TOKEN_FD:-}" ]] || exit 82
    [[ -e "/proc/self/fd/${FIXTURE_VARIABLE_FD}" && ! -e "/proc/self/fd/${FIXTURE_READ_FD}" && ! -e "/proc/self/fd/${FIXTURE_DISPATCH_FD}" ]] || exit 85
    if [[ -n "${FIXTURE_WRITE_RC:-}" ]]; then
      exit "${FIXTURE_WRITE_RC}"
    fi
    ;;
esac
SH
  cat > "${work}/old/scripts/deploy/check-ci-green.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
[[ -z "${ORION_RELEASE_VARIABLE_TOKEN_FD:-}" && -z "${ORION_RELEASE_DISPATCH_TOKEN_FD:-}" ]] || exit 83
[[ -e "/proc/self/fd/${FIXTURE_READ_FD}" && ! -e "/proc/self/fd/${FIXTURE_VARIABLE_FD}" && ! -e "/proc/self/fd/${FIXTURE_DISPATCH_FD}" ]] || exit 86
printf '%s|%s\n' "${BASH_SOURCE[0]}" "$*" >> "${FIXTURE_CALLS}"
if [[ "${FIXTURE_CI_SLOW:-}" == 1 ]]; then
  trap '' TERM
  while :; do sleep 60; done
fi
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
  mapfile -t timeout_calls < "${FIXTURE_TIMEOUT_CALLS}"
  (( ${#timeout_calls[@]} == 3 )) || fail
  [[ "${timeout_calls[0]}" == "${FIXTURE_CI_GREEN}" && "${timeout_calls[1]}" == "${work}/old/scripts/deploy/gh-as.sh" && "${timeout_calls[2]}" == "${work}/old/scripts/deploy/gh-as.sh" ]] || fail
  : > "${work}/calls"
  : > "${FIXTURE_TIMEOUT_CALLS}"
  (
    unset ORION_RELEASE_DISPATCH_TOKEN_FD
    closed_dispatch="${fixture_dispatch_fd}"
    exec {closed_dispatch}<&-
    cd "${work}/caller"
    "${work}/old/scripts/deploy/rotate-release-pin.sh" --new-root "${work}/new" --expected-new-sha "${expected}" --pin-name ORION_PIN_TOOL_SHA
  )
  mapfile -t calls < "${work}/calls"
  mapfile -t timeout_calls < "${FIXTURE_TIMEOUT_CALLS}"
  (( ${#calls[@]} == 3 && ${#timeout_calls[@]} == 3 )) || fail
  [[ "${calls[0]}" == "${FIXTURE_CI_GREEN}|${expected}" && "${calls[1]}" == "${work}/old/scripts/deploy/gh-as.sh|variable -- variable set ORION_PIN_TOOL_SHA --env production --body ${expected}" && "${calls[2]}" == "${work}/old/scripts/deploy/gh-as.sh|read -- variable get ORION_PIN_TOOL_SHA --env production" ]] || fail
  : > "${work}/calls"
  : > "${FIXTURE_TIMEOUT_CALLS}"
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
  if ORION_RELEASE_VARIABLE_TOKEN_FD="${fixture_read_fd}" "${work}/old/scripts/deploy/rotate-release-pin.sh" --new-root "${work}/new" --expected-new-sha "${expected}" --pin-name ORION_PIN_TOOL_SHA >/dev/null 2>&1; then
    fail
  fi
  if ORION_RELEASE_DISPATCH_TOKEN_FD=invalid "${work}/old/scripts/deploy/rotate-release-pin.sh" --new-root "${work}/new" --expected-new-sha "${expected}" --pin-name ORION_PIN_TOOL_SHA >/dev/null 2>&1; then
    fail
  fi
  if (unset ORION_RELEASE_READ_TOKEN_FD; "${work}/old/scripts/deploy/rotate-release-pin.sh" --new-root "${work}/new" --expected-new-sha "${expected}" --pin-name ORION_PIN_TOOL_SHA) >/dev/null 2>&1; then
    fail
  fi
  if ORION_RELEASE_DISPATCH_TOKEN_FD="${fixture_read_fd}" "${work}/old/scripts/deploy/rotate-release-pin.sh" --new-root "${work}/new" --expected-new-sha "${expected}" --pin-name ORION_PIN_TOOL_SHA >/dev/null 2>&1; then
    fail
  fi
  if ORION_RELEASE_READ_TOKEN_FD=0 "${work}/old/scripts/deploy/rotate-release-pin.sh" --new-root "${work}/new" --expected-new-sha "${expected}" --pin-name ORION_PIN_TOOL_SHA >/dev/null 2>&1; then
    fail
  fi
  [[ ! -s "${work}/calls" && ! -s "${FIXTURE_TIMEOUT_CALLS}" && ! -e "${FIXTURE_CANARY}" ]] || fail
  if FIXTURE_CI_SLOW=1 "${work}/old/scripts/deploy/rotate-release-pin.sh" --new-root "${work}/new" --expected-new-sha "${expected}" --pin-name ORION_PIN_TOOL_SHA >/dev/null 2>&1; then
    fail
  fi
  mapfile -t calls < "${work}/calls"
  mapfile -t timeout_calls < "${FIXTURE_TIMEOUT_CALLS}"
  (( ${#calls[@]} == 1 && ${#timeout_calls[@]} == 1 )) || fail
  [[ "${calls[0]}" == "${FIXTURE_CI_GREEN}|${expected}" && "${timeout_calls[0]}" == "${FIXTURE_CI_GREEN}" && ! -e "${FIXTURE_CANARY}" ]] || fail
  # After the write attempt, a failure is indeterminate rather than a preserved old pin.
  : > "${work}/calls"
  rc=0
  FIXTURE_WRITE_RC=1 "${work}/old/scripts/deploy/rotate-release-pin.sh" --new-root "${work}/new" --expected-new-sha "${expected}" --pin-name ORION_PIN_TOOL_SHA >/dev/null 2>"${work}/stderr" || rc=$?
  mapfile -t calls < "${work}/calls"
  [[ "${rc}" == 3 && "$(<"${work}/stderr")" == "release pin state indeterminate" ]] || fail
  (( ${#calls[@]} == 2 )) || fail
  [[ "${calls[1]}" == "${work}/old/scripts/deploy/gh-as.sh|variable -- variable set ORION_PIN_TOOL_SHA --env production --body ${expected}" ]] || fail
  : > "${work}/calls"
  rc=0
  FIXTURE_READ_RC=1 "${work}/old/scripts/deploy/rotate-release-pin.sh" --new-root "${work}/new" --expected-new-sha "${expected}" --pin-name ORION_PIN_TOOL_SHA >/dev/null 2>"${work}/stderr" || rc=$?
  mapfile -t calls < "${work}/calls"
  [[ "${rc}" == 3 && "$(<"${work}/stderr")" == "release pin state indeterminate" ]] || fail
  (( ${#calls[@]} == 3 )) || fail
  : > "${work}/calls"
  rc=0
  FIXTURE_EXPECTED_SHA=fedcba9876543210fedcba9876543210fedcba98 "${work}/old/scripts/deploy/rotate-release-pin.sh" --new-root "${work}/new" --expected-new-sha "${expected}" --pin-name ORION_PIN_TOOL_SHA >/dev/null 2>"${work}/stderr" || rc=$?
  mapfile -t calls < "${work}/calls"
  [[ "${rc}" == 3 && "$(<"${work}/stderr")" == "release pin state indeterminate" ]] || fail
  (( ${#calls[@]} == 3 )) || fail
  [[ "${calls[2]}" == "${work}/old/scripts/deploy/gh-as.sh|read -- variable get ORION_PIN_TOOL_SHA --env production" && ! -e "${FIXTURE_CANARY}" ]] || fail
  exec {fixture_read_fd}<&-
  exec {fixture_variable_fd}<&-
  exec {fixture_dispatch_fd}<&-
  printf 'release pin rotation offline fixtures ok: 15\n'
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
validate_role_fds
run_role read "${CI_GREEN}" "${EXPECTED_NEW_SHA}" >/dev/null || fail
run_role variable "${GH_AS}" variable -- variable set "${PIN_NAME}" --env production --body "${EXPECTED_NEW_SHA}" || indeterminate
REGISTERED_SHA="$(run_role read "${GH_AS}" read -- variable get "${PIN_NAME}" --env production)" || indeterminate
[[ "${REGISTERED_SHA}" == "${EXPECTED_NEW_SHA}" ]] || indeterminate
