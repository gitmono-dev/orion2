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
  libra init "${work}/pin"
  mkdir -p "${work}/pin/scripts/deploy" "${work}/caller"
  cp "${SCRIPT_DIR}/with-release-pins.sh" "${work}/pin/scripts/deploy/with-release-pins.sh"
  cp "${SCRIPT_DIR}/release-root.sh" "${work}/pin/scripts/deploy/release-root.sh"
  python3 - "${work}/pin/scripts/deploy/with-release-pins.sh" "$(id -u)" <<'PY'
from pathlib import Path
import sys
path = Path(sys.argv[1])
content = path.read_text(encoding="utf-8")
lines = content.splitlines()
matches = [index for index, line in enumerate(lines) if line.startswith('"${ROOT_CHECKER}" --check-pin-path')]
assert len(matches) == 1
lines[matches[0]] = lines[matches[0]].replace("--expected-owner 0", f"--expected-owner {sys.argv[2]}")
matches = [index for index, line in enumerate(lines) if line.startswith('"${ROOT_CHECKER}" --check-root')]
assert len(matches) == 1
lines[matches[0]] = lines[matches[0]].replace(" || fail", f" --expected-owner {sys.argv[2]} || fail")
path.write_text("\n".join(lines) + "\n", encoding="utf-8")
PY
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
  printf 'fixture pread\n' > "${work}/pin/scripts/deploy/pread-token.py"
  chmod 0755 "${work}/pin/scripts/deploy/"*.sh
  (cd "${work}/pin" && libra config user.name "Orion Fixture" && libra config user.email "orion-fixture@localhost" && libra add scripts/deploy && libra commit -m "fixture pin wrapper" && libra switch --detach HEAD)
  expected="$(cd "${work}/pin" && libra rev-parse HEAD)"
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
  (( ${#calls[@]} == 1 )) || fail
  [[ "${calls[0]}" == "${work}/pin/scripts/deploy/gh-as.sh|read -- variable get ORION_PIN_TOOL_SHA --env production" ]] || fail
  [[ "$(<"${work}/pin/scripts/deploy/with-release-pins.sh")" == *'CI_GREEN="${PIN_TOOL_ROOT}/scripts/deploy/check-ci-green.sh"'* ]] || fail
  [[ "$(<"${work}/pin/scripts/deploy/with-release-pins.sh")" == *'PIN_CHECKER="${PIN_TOOL_ROOT}/scripts/deploy/check-release-pins.sh"'* ]] || fail
  mkdir -p "${work}/candidate/scripts/deploy"
  cp "${SCRIPT_DIR}/with-release-pins.sh" "${work}/candidate/scripts/deploy/with-release-pins.sh"
  if (cd "${caller}" && PIN_TOOL_ROOT="${work}/pin" ORION_EXPECTED_PIN_TOOL_SHA="${expected}" FIXTURE_CALLS="${work}/calls" FIXTURE_EXPECTED_SHA="${expected}" "${work}/candidate/scripts/deploy/with-release-pins.sh") >/dev/null 2>&1; then
    fail
  fi
  mapfile -t calls < "${work}/calls"
  (( ${#calls[@]} == 1 )) || fail
  printf 'release pin wrapper offline fixtures ok: fixed paths, candidate rejected\n'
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

ROOT_CHECKER="${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh"
[[ -x "${ROOT_CHECKER}" ]] || fail
CALLER_ROOT="$(pwd -P)"
"${ROOT_CHECKER}" --check-pin-path "${PIN_TOOL_ROOT}" --expected-owner 0 --caller-root "${CALLER_ROOT}" || fail
"${ROOT_CHECKER}" --check-root "${PIN_TOOL_ROOT}" --expected-head "${ORION_EXPECTED_PIN_TOOL_SHA}" || fail

for TOOL_NAME in gh-as.sh pread-token.py check-ci-green.sh check-release-pins.sh release-root.sh with-release-pins.sh; do
  TOOL_PATH="scripts/deploy/${TOOL_NAME}"
  TOOL_FILE="${PIN_TOOL_ROOT}/${TOOL_PATH}"
  [[ -f "${TOOL_FILE}" && ! -L "${TOOL_FILE}" ]] || fail
  EXPECTED_BLOB="$(cd "${PIN_TOOL_ROOT}" && libra ls-tree --format '%(objectname)' "${ORION_EXPECTED_PIN_TOOL_SHA}" "${TOOL_PATH}")" || fail
  [[ "${EXPECTED_BLOB}" =~ ${SHA_PATTERN} ]] || fail
  ACTUAL_BLOB="$(cd "${PIN_TOOL_ROOT}" && libra ls-tree --format '%(objectname)' HEAD "${TOOL_PATH}")" || fail
  [[ "${ACTUAL_BLOB}" == "${EXPECTED_BLOB}" ]] || fail
  EXPECTED_HASH="$(cd "${PIN_TOOL_ROOT}" && libra cat-file -p "${EXPECTED_BLOB}" | sha256sum)"
  EXPECTED_HASH="${EXPECTED_HASH%% *}"
  ACTUAL_HASH="$(sha256sum "${TOOL_FILE}")"
  ACTUAL_HASH="${ACTUAL_HASH%% *}"
  [[ -n "${EXPECTED_HASH}" && "${ACTUAL_HASH}" == "${EXPECTED_HASH}" ]] || fail
done

GH_AS="${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh"
CI_GREEN="${PIN_TOOL_ROOT}/scripts/deploy/check-ci-green.sh"
PIN_CHECKER="${PIN_TOOL_ROOT}/scripts/deploy/check-release-pins.sh"
[[ -x "${GH_AS}" && -x "${CI_GREEN}" && -x "${PIN_CHECKER}" ]] || fail
REGISTERED_SHA="$(timeout 30 "${GH_AS}" read -- variable get ORION_PIN_TOOL_SHA --env production)" || fail
[[ "${REGISTERED_SHA}" == "${ORION_EXPECTED_PIN_TOOL_SHA}" ]] || fail
