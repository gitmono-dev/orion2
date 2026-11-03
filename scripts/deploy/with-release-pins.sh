#!/usr/bin/env bash
set -euo pipefail
umask 077

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
SHA_PATTERN='^[0-9a-f]{40}$'

fail() {
  printf 'release pin authorization rejected\n' >&2
  exit 2
}

offline_fixtures() {
  local work caller expected before
  work="$(mktemp -d "${SCRIPT_DIR}/../../target/tmp/prd86-wrapper.XXXXXX")"
  work="$(cd "${work}" && pwd)"
  trap "rm -rf -- '${work}'" EXIT
  mkdir -p "${work}/pin/scripts/deploy" "${work}/caller"
  cp "${SCRIPT_DIR}/with-release-pins.sh" "${work}/pin/scripts/deploy/with-release-pins.sh"
  expected=0123456789abcdef0123456789abcdef01234567
  cat > "${work}/pin/scripts/deploy/gh-as.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
printf '%s|%s\n' "${BASH_SOURCE[0]}" "$*" >> "${FIXTURE_CALLS}"
printf '%s\n' "${FIXTURE_EXPECTED_SHA}"
SH
  cat > "${work}/pin/scripts/deploy/check-ci-green.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
printf '%s|%s\n' "${BASH_SOURCE[0]}" "$*" >> "${FIXTURE_CALLS}"
SH
  cat > "${work}/pin/scripts/deploy/check-release-pins.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
printf '%s|%s\n' "${BASH_SOURCE[0]}" "$*" >> "${FIXTURE_CALLS}"
SH
  chmod 0755 "${work}/pin/scripts/deploy/"*.sh
  : > "${work}/calls"
  caller="$(cd "${work}/caller" && pwd)"
  before="$(cd "${work}/caller" && pwd)"
  (
    cd "${caller}"
    export PIN_TOOL_ROOT="${work}/pin"
    export ORION_EXPECTED_PIN_TOOL_SHA="${expected}"
    export FIXTURE_CALLS="${work}/calls"
    export FIXTURE_EXPECTED_SHA="${expected}"
    "${work}/pin/scripts/deploy/with-release-pins.sh"
    [[ "$(pwd)" == "${before}" ]]
  )
  mapfile -t calls < "${work}/calls"
  (( ${#calls[@]} == 3 )) || fail
  [[ "${calls[0]}" == "${work}/pin/scripts/deploy/gh-as.sh|read -- variable get ORION_PIN_TOOL_SHA --env production" ]] || fail
  [[ "${calls[1]}" == "${work}/pin/scripts/deploy/check-ci-green.sh|${expected}" ]] || fail
  [[ "${calls[2]}" == "${work}/pin/scripts/deploy/check-release-pins.sh|--authorized" ]] || fail
  mkdir -p "${work}/candidate/scripts/deploy"
  cp "${SCRIPT_DIR}/with-release-pins.sh" "${work}/candidate/scripts/deploy/with-release-pins.sh"
  if (cd "${caller}" && PIN_TOOL_ROOT="${work}/pin" ORION_EXPECTED_PIN_TOOL_SHA="${expected}" FIXTURE_CALLS="${work}/calls" FIXTURE_EXPECTED_SHA="${expected}" "${work}/candidate/scripts/deploy/with-release-pins.sh") >/dev/null 2>&1; then
    fail
  fi
  mapfile -t calls < "${work}/calls"
  (( ${#calls[@]} == 3 )) || fail
  printf 'release pin wrapper offline fixtures ok: 3 tools, candidate rejected\n'
}

if [[ "${1:-}" == "--offline-fixtures" ]]; then
  (( $# == 1 )) || fail
  offline_fixtures
  exit 0
fi
(( $# == 0 )) || fail
[[ -n "${PIN_TOOL_ROOT:-}" && "${PIN_TOOL_ROOT}" == /* && "${PIN_TOOL_ROOT}" != "/" ]] || fail
[[ -d "${PIN_TOOL_ROOT}" && ! -L "${PIN_TOOL_ROOT}" ]] || fail
[[ "${SCRIPT_DIR}" == "${PIN_TOOL_ROOT}/scripts/deploy" ]] || fail
[[ "${ORION_EXPECTED_PIN_TOOL_SHA:-}" =~ ${SHA_PATTERN} ]] || fail

GH_AS="${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh"
CI_GREEN="${PIN_TOOL_ROOT}/scripts/deploy/check-ci-green.sh"
PIN_CHECKER="${PIN_TOOL_ROOT}/scripts/deploy/check-release-pins.sh"
[[ -x "${GH_AS}" && -x "${CI_GREEN}" && -x "${PIN_CHECKER}" ]] || fail
REGISTERED_SHA="$(timeout 30 "${GH_AS}" read -- variable get ORION_PIN_TOOL_SHA --env production)" || fail
[[ "${REGISTERED_SHA}" == "${ORION_EXPECTED_PIN_TOOL_SHA}" ]] || fail
timeout 30 "${CI_GREEN}" "${ORION_EXPECTED_PIN_TOOL_SHA}" >/dev/null || fail
timeout 30 "${PIN_CHECKER}" --authorized || fail
