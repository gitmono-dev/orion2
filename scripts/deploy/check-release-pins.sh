#!/usr/bin/env bash
set -euo pipefail
umask 077

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
SHA_PATTERN='^[0-9a-f]{40}$'

fail() {
  printf 'release pin check rejected\n' >&2
  exit 2
}

write_libra_failure_fixture() {
  local bin="$1"
  mkdir -p "${bin}"
  cat > "${bin}/libra" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
if [[ "${FIXTURE_LIBRA_FAILURE:-}" == status-clean && "${1:-}" == status ]]; then
  exit 0
fi
if [[ "${FIXTURE_LIBRA_FAILURE:-}" == "${1:-}-slow" ]]; then
  exec sleep 60
fi
if [[ "${FIXTURE_LIBRA_FAILURE:-}" == "${1:-}" ]]; then
  exit 128
fi
exec "${FIXTURE_REAL_LIBRA}" "$@"
SH
  chmod 0755 "${bin}/libra"
}

validate_sha() {
  [[ "$1" =~ ${SHA_PATTERN} ]] || fail
}

read_pin() {
  local name="$1"
  [[ "${name}" == "ORION_GH_AS_SHA" || "${name}" == "ORION_CI_GREEN_SHA" ]] || fail
  timeout 30 "${SCRIPT_DIR}/gh-as.sh" read -- variable get "${name}" --env production
}

assert_blob() {
  local root="$1" expected_sha="$2" relative_path="$3" disk_file="$4"
  local expected_blob actual_blob expected_hash actual_hash
  validate_sha "${expected_sha}"
  [[ "${root}" == /* && -d "${root}" && ! -L "${root}" ]] || fail
  [[ "${disk_file}" == "${root}/"* && -f "${disk_file}" && ! -L "${disk_file}" ]] || fail
  expected_blob="$(cd "${root}" && libra ls-tree --format '%(objectname)' "${expected_sha}" "${relative_path}")" || fail
  [[ "${expected_blob}" =~ ${SHA_PATTERN} ]] || fail
  actual_blob="$(cd "${root}" && libra ls-tree --format '%(objectname)' HEAD "${relative_path}")" || fail
  [[ "${actual_blob}" == "${expected_blob}" ]] || fail
  expected_hash="$(cd "${root}" && libra cat-file -p "${expected_blob}" | sha256sum)"
  expected_hash="${expected_hash%% *}"
  actual_hash="$(sha256sum "${disk_file}")"
  actual_hash="${actual_hash%% *}"
  [[ -n "${expected_hash}" && "${actual_hash}" == "${expected_hash}" ]] || fail
}

assert_root() {
  local root="$1" expected_sha="$2" canonical actual_sha
  validate_sha "${expected_sha}"
  [[ "${root}" == /* && -d "${root}" && ! -L "${root}" ]] || fail
  canonical="$(realpath -e -- "${root}")" || fail
  [[ "${root}" == "${canonical}" ]] || fail
  (cd "${root}" && timeout --signal=TERM --kill-after=5s 30s libra status --quiet --exit-code --no-branch --untracked-files=all) || fail
  if (cd "${root}" || exit 2; libra symbolic-ref -q HEAD >/dev/null 2>&1); then
    fail
  else
    [[ "$?" == 1 ]] || fail
  fi
  actual_sha="$(cd "${root}" && libra rev-parse HEAD)" || fail
  [[ "${actual_sha}" == "${expected_sha}" ]] || fail
}

assert_registered_tool() {
  local name="$1" relative_path="$2" expected_sha root
  if ! expected_sha="$(read_pin "${name}")"; then
    fail
  fi
  validate_sha "${expected_sha}"
  root="${BOOTSTRAP_TOOL_ROOT:-${PIN_TOOL_ROOT:-}}"
  [[ -n "${root}" ]] || fail
  assert_root "${root}" "${expected_sha}"
  assert_blob "${root}" "${expected_sha}" "${relative_path}" "${root}/${relative_path}"
}

offline_fixtures() {
  local root work sha
  root="$(cd "${SCRIPT_DIR}/../.." && pwd)"
  work="$(mktemp -d "${root}/target/tmp/prd83-pins.XXXXXX")"
  trap 'rm -rf -- "${work}"' RETURN
  sha="$(cd "${root}" && libra rev-parse HEAD)"
  assert_blob "${root}" "${sha}" scripts/deploy/gh-as.sh "${root}/scripts/deploy/gh-as.sh"
  assert_blob "${root}" "${sha}" scripts/deploy/check-ci-green.sh "${root}/scripts/deploy/check-ci-green.sh"
  cp "${root}/scripts/deploy/gh-as.sh" "${work}/gh-as.sh"
  cp "${root}/scripts/deploy/check-ci-green.sh" "${work}/check-ci-green.sh"
  printf 'fixture mismatch\n' >> "${work}/gh-as.sh"
  printf 'fixture mismatch\n' >> "${work}/check-ci-green.sh"
  reject_blob "${root}" "${sha}" scripts/deploy/gh-as.sh "${work}/gh-as.sh"
  reject_blob "${root}" "${sha}" scripts/deploy/check-ci-green.sh "${work}/check-ci-green.sh"
  reject_sha ''
  reject_sha ''
  reject_sha 'abc'
  reject_sha 'ABC'
  reject_sha '0123456789ABCDEF0123456789ABCDEF01234567'
  reject_sha 'gggggggggggggggggggggggggggggggggggggggg'
  printf 'release pin offline fixtures ok: 10\n'
}

reject_blob() {
  local rc
  set +e
  (assert_blob "$@") >/dev/null 2>&1
  rc=$?
  set -e
  [[ "${rc}" == "2" ]] || fail
}

reject_sha() {
  local rc
  set +e
  (validate_sha "$1") >/dev/null 2>&1
  rc=$?
  set -e
  [[ "${rc}" == "2" ]] || fail
}

pin_root_path_fixtures() {
  local root work checker owner wrong_owner rc
  root="$(cd "${SCRIPT_DIR}/../.." && pwd)"
  work="$(mktemp -d "${root}/target/tmp/prd91-pin-path.XXXXXX")"
  work="$(cd "${work}" && pwd)"
  trap "rm -rf -- '${work}'" EXIT
  checker="${root}/scripts/deploy/release-root.sh"
  owner="$(id -u)"
  wrong_owner=$((owner + 1))
  export FIXTURE_CANARY="${work}/gh-called"
  mkdir -p "${work}/bin" "${work}/valid" "${work}/caller"
  cat > "${work}/bin/gh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
: > "${FIXTURE_CANARY}"
exit 99
SH
  chmod 0755 "${work}/bin/gh"
  export PATH="${work}/bin:${PATH}"

  "${checker}" --check-pin-path "${work}/valid" --expected-owner "${owner}" --caller-root "${work}/caller"
  [[ ! -e "${FIXTURE_CANARY}" ]] || fail

  reject_pin_path() {
    set +e
    "${checker}" "$@" >/dev/null 2>&1
    rc=$?
    set -e
    [[ "${rc}" == "2" ]] || fail
    [[ ! -e "${FIXTURE_CANARY}" ]] || fail
  }

  reject_pin_path --check-pin-path relative --expected-owner "${owner}" --caller-root "${work}/caller"
  ln -s "${work}/valid" "${work}/linked"
  reject_pin_path --check-pin-path "${work}/linked" --expected-owner "${owner}" --caller-root "${work}/caller"
  reject_pin_path --check-pin-path "${work}/valid" --expected-owner "${owner}" --caller-root "${work}/valid"
  reject_pin_path --check-pin-path "${work}/valid" --expected-owner "${wrong_owner}" --caller-root "${work}/caller"
  chmod 0777 "${work}/valid"
  reject_pin_path --check-pin-path "${work}/valid" --expected-owner "${owner}" --caller-root "${work}/caller"
  chmod 0755 "${work}/valid"
  mkdir -p "${work}/writable/child"
  chmod 0777 "${work}/writable"
  reject_pin_path --check-pin-path "${work}/writable/child" --expected-owner "${owner}" --caller-root "${work}/caller"
  chmod 0755 "${work}/writable"

  mkdir -p "${work}/wrapper/scripts/deploy"
  cp "${root}/scripts/deploy/with-release-pins.sh" "${work}/wrapper/scripts/deploy/with-release-pins.sh"
  cp "${checker}" "${work}/wrapper/scripts/deploy/release-root.sh"
  for tool in gh-as.sh check-ci-green.sh check-release-pins.sh; do
    cp "${work}/bin/gh" "${work}/wrapper/scripts/deploy/${tool}"
  done
  if (cd "${work}/wrapper" && PIN_TOOL_ROOT="${work}/wrapper" ORION_EXPECTED_PIN_TOOL_SHA=0123456789abcdef0123456789abcdef01234567 FIXTURE_CANARY="${FIXTURE_CANARY}" "${work}/wrapper/scripts/deploy/with-release-pins.sh") >/dev/null 2>&1; then
    fail
  fi
  [[ ! -e "${FIXTURE_CANARY}" ]] || fail
  printf 'pin root path fixtures ok: 8\n'
}

pin_root_checkout_fixtures() {
  local root work expected other_sha query
  local -a timeout_calls
  root="$(cd "${SCRIPT_DIR}/../.." && pwd)"
  work="$(mktemp -d "${root}/target/tmp/prd92-pin-checkout.XXXXXX")"
  work="$(cd "${work}" && pwd)"
  trap "rm -rf -- '${work}'" EXIT
  libra init "${work}/pin"
  mkdir -p "${work}/pin/scripts/deploy" "${work}/caller"
  cp "${root}/scripts/deploy/with-release-pins.sh" "${work}/pin/scripts/deploy/with-release-pins.sh"
  cp "${root}/scripts/deploy/release-root.sh" "${work}/pin/scripts/deploy/release-root.sh"
  # Commit the checker canary into the fixture so its blob remains authentic.
  python3 - "${work}/pin/scripts/deploy/release-root.sh" <<'PY'
from pathlib import Path
import sys
path = Path(sys.argv[1])
content = path.read_text(encoding="utf-8")
marker = 'set -euo pipefail\n'
assert content.count(marker) == 1
content = content.replace(marker, marker + 'if [[ -n "${FIXTURE_CHECKER_CALLS:-}" ]]; then printf "checker\\n" >> "${FIXTURE_CHECKER_CALLS}"; fi\n' + 'if [[ -n "${FIXTURE_CHECKER_SLOW:-}" && "${FIXTURE_CHECKER_SLOW}" == "${1:-}" ]]; then exec sleep 60; fi\n', 1)
path.write_text(content, encoding="utf-8")
PY
  python3 - "${work}/pin/scripts/deploy/with-release-pins.sh" "$(id -u)" <<'PY'
from pathlib import Path
import sys
path = Path(sys.argv[1])
lines = path.read_text(encoding="utf-8").splitlines()
matches = [index for index, line in enumerate(lines) if line.startswith('precheck_pin_root "${PIN_TOOL_ROOT}" 0 ')]
assert len(matches) == 1
lines[matches[0]] = lines[matches[0]].replace(' 0 ', f' {sys.argv[2]} ', 1)
matches = [index for index, line in enumerate(lines) if line.startswith('timeout --signal=TERM --kill-after=5s 45s "${ROOT_CHECKER}" --check-pin-path')]
assert len(matches) == 1
lines[matches[0]] = lines[matches[0]].replace("--expected-owner 0", f"--expected-owner {sys.argv[2]}")
matches = [index for index, line in enumerate(lines) if line.startswith('timeout --signal=TERM --kill-after=5s 45s "${ROOT_CHECKER}" --check-root')]
assert len(matches) == 1
lines[matches[0]] = lines[matches[0]].replace(" || fail", f" --expected-owner {sys.argv[2]} || fail")
path.write_text("\n".join(lines) + "\n", encoding="utf-8")
PY
  cat > "${work}/pin/scripts/deploy/gh-as.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
printf 'read\n' >> "${FAKE_READS}"
if [[ "${FAKE_READ_RC}" != "0" ]]; then
  exit "${FAKE_READ_RC}"
fi
printf '%s\n' "${FAKE_PIN}"
SH
  cat > "${work}/pin/scripts/deploy/check-ci-green.sh" <<'SH'
#!/usr/bin/env bash
exit 99
SH
  cat > "${work}/pin/scripts/deploy/check-release-pins.sh" <<'SH'
#!/usr/bin/env bash
exit 99
SH
  printf 'fixture pread\n' > "${work}/pin/scripts/deploy/pread-token.py"
  chmod 0755 "${work}/pin/scripts/deploy/"*.sh
  (cd "${work}/pin" && libra config user.name "Orion Fixture" && libra config user.email "orion-fixture@localhost" && libra add scripts/deploy && libra commit -m "fixture pin checkout" && libra switch --detach HEAD)
  expected="$(cd "${work}/pin" && libra rev-parse HEAD)"
  other_sha=0123456789abcdef0123456789abcdef01234567
  [[ "${other_sha}" != "${expected}" ]] || other_sha=fedcba9876543210fedcba9876543210fedcba98
  export FIXTURE_CHECKER_CALLS="${work}/checker-calls"

  run_wrapper() {
    local expected_rc="$1" expected_sha="$2" fake_sha="$3" fake_rc="$4" rc
    rm -f -- "${work}/reads" "${FIXTURE_CHECKER_CALLS}"
    set +e
    (cd "${work}/caller" && PIN_TOOL_ROOT="${work}/pin" ORION_EXPECTED_PIN_TOOL_SHA="${expected_sha}" FAKE_READS="${work}/reads" FAKE_PIN="${fake_sha}" FAKE_READ_RC="${fake_rc}" "${work}/pin/scripts/deploy/with-release-pins.sh") >/dev/null 2>&1
    rc=$?
    set -e
    [[ "${rc}" == "${expected_rc}" ]] || fail
  }

  run_wrapper 0 "${expected}" "${expected}" 0
  [[ -e "${work}/reads" && -e "${FIXTURE_CHECKER_CALLS}" ]] || fail

  # A modified checker must not execute, even if status falsely says clean.
  export FIXTURE_REAL_LIBRA FIXTURE_REAL_TIMEOUT
  FIXTURE_REAL_LIBRA="$(command -v libra)"
  FIXTURE_REAL_TIMEOUT="$(command -v timeout)"
  write_libra_failure_fixture "${work}/bin"
  export PATH="${work}/bin:${PATH}"
  cp "${work}/pin/scripts/deploy/release-root.sh" "${work}/checker.good"
  cat > "${work}/pin/scripts/deploy/release-root.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
: > "${FIXTURE_CHECKER_CALLS}"
"${PIN_TOOL_ROOT}/scripts/deploy/gh-as.sh"
exit 2
SH
  run_wrapper 2 "${expected}" "${expected}" 0
  [[ ! -e "${FIXTURE_CHECKER_CALLS}" && ! -e "${work}/reads" ]] || fail
  export FIXTURE_LIBRA_FAILURE=status-clean
  run_wrapper 2 "${expected}" "${expected}" 0
  [[ ! -e "${FIXTURE_CHECKER_CALLS}" && ! -e "${work}/reads" ]] || fail
  unset FIXTURE_LIBRA_FAILURE
  cp "${work}/checker.good" "${work}/pin/scripts/deploy/release-root.sh"

  printf 'dirty\n' > "${work}/pin/untracked"
  run_wrapper 2 "${expected}" "${expected}" 0
  [[ ! -e "${FIXTURE_CHECKER_CALLS}" && ! -e "${work}/reads" ]] || fail
  rm -f -- "${work}/pin/untracked"

  # Override configured branch headers and hidden untracked files before the checker.
  (cd "${work}/pin" && libra config status.branch true && libra config status.showUntrackedFiles no)
  [[ -n "$(cd "${work}/pin" && libra status --short --untracked-files=all)" ]] || fail
  run_wrapper 0 "${expected}" "${expected}" 0
  [[ -e "${work}/reads" && -e "${FIXTURE_CHECKER_CALLS}" ]] || fail
  printf 'dirty\n' > "${work}/pin/untracked"
  [[ -z "$(cd "${work}/pin" && libra status --short --no-branch)" ]] || fail
  run_wrapper 2 "${expected}" "${expected}" 0
  [[ ! -e "${FIXTURE_CHECKER_CALLS}" && ! -e "${work}/reads" ]] || fail
  rm -f -- "${work}/pin/untracked"
  mkdir -p "${work}/pin/nested-metadata/.libra"
  printf 'fixture\n' > "${work}/pin/nested-metadata/.libra/marker"
  [[ -z "$(cd "${work}/pin" && libra status --short --no-branch --untracked-files=normal)" ]] || fail
  [[ -n "$(cd "${work}/pin" && libra status --short --no-branch --untracked-files=all)" ]] || fail
  run_wrapper 2 "${expected}" "${expected}" 0
  [[ ! -e "${FIXTURE_CHECKER_CALLS}" && ! -e "${work}/reads" ]] || fail
  rm -rf -- "${work}/pin/nested-metadata"
  (cd "${work}/pin" && libra config unset status.showUntrackedFiles && libra config unset status.branch)

  (cd "${work}/pin" && libra switch main)
  run_wrapper 2 "${expected}" "${expected}" 0
  [[ ! -e "${FIXTURE_CHECKER_CALLS}" && ! -e "${work}/reads" ]] || fail
  (cd "${work}/pin" && libra switch --detach "${expected}")
  run_wrapper 2 '' "${expected}" 0
  [[ ! -e "${FIXTURE_CHECKER_CALLS}" && ! -e "${work}/reads" ]] || fail
  run_wrapper 2 abc "${expected}" 0
  [[ ! -e "${FIXTURE_CHECKER_CALLS}" && ! -e "${work}/reads" ]] || fail
  run_wrapper 2 "${other_sha}" "${expected}" 0
  [[ ! -e "${FIXTURE_CHECKER_CALLS}" && ! -e "${work}/reads" ]] || fail
  run_wrapper 2 "${expected}" "${expected}" 1
  [[ -e "${FIXTURE_CHECKER_CALLS}" && -e "${work}/reads" ]] || fail
  run_wrapper 2 "${expected}" "${other_sha}" 0
  [[ -e "${FIXTURE_CHECKER_CALLS}" && -e "${work}/reads" ]] || fail

  # Failed and timed-out Libra queries must not execute the checker or read GH.
  export FIXTURE_LIBRA_FAILURE=status
  run_wrapper 2 "${expected}" "${expected}" 0
  [[ ! -e "${FIXTURE_CHECKER_CALLS}" && ! -e "${work}/reads" ]] || fail
  FIXTURE_LIBRA_FAILURE=symbolic-ref
  run_wrapper 2 "${expected}" "${expected}" 0
  [[ ! -e "${FIXTURE_CHECKER_CALLS}" && ! -e "${work}/reads" ]] || fail
  cat > "${work}/bin/timeout" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
[[ "${1:-}" == --signal=TERM && "${2:-}" == --kill-after=5s ]] || exit 97
if [[ "${3:-}" == 30s && "${4:-}" == libra ]]; then
  printf 'libra:%s\n' "${5:-}" >> "${FIXTURE_TIMEOUT_CALLS}"
  if [[ "${FIXTURE_LIBRA_FAILURE:-}" == "${5:-}-slow" ]]; then
    shift 3
    exec "${FIXTURE_REAL_TIMEOUT}" --signal=TERM --kill-after=1s 0.1s "$@"
  fi
elif [[ "${3:-}" == 45s && "${4:-}" == "${PIN_TOOL_ROOT}/scripts/deploy/release-root.sh" ]]; then
  printf 'checker:%s\n' "${5:-}" >> "${FIXTURE_TIMEOUT_CALLS}"
  if [[ -n "${FIXTURE_CHECKER_SLOW:-}" && "${FIXTURE_CHECKER_SLOW}" == "${5:-}" ]]; then
    shift 3
    exec "${FIXTURE_REAL_TIMEOUT}" --signal=TERM --kill-after=1s 0.1s "$@"
  fi
else
  exit 97
fi
exec "${FIXTURE_REAL_TIMEOUT}" "$@"
SH
  chmod 0755 "${work}/bin/timeout"
  export FIXTURE_TIMEOUT_CALLS="${work}/timeout-calls"
  for query in status symbolic-ref rev-parse ls-tree cat-file; do
    : > "${FIXTURE_TIMEOUT_CALLS}"
    FIXTURE_LIBRA_FAILURE="${query}-slow"
    run_wrapper 2 "${expected}" "${expected}" 0
    mapfile -t timeout_calls < "${FIXTURE_TIMEOUT_CALLS}"
    [[ " ${timeout_calls[*]} " == *" libra:${query} "* ]] || fail
    [[ ! -e "${FIXTURE_CHECKER_CALLS}" && ! -e "${work}/reads" ]] || fail
  done
  unset FIXTURE_LIBRA_FAILURE
  export FIXTURE_CHECKER_SLOW
  for query in --check-pin-path --check-root; do
    : > "${FIXTURE_TIMEOUT_CALLS}"
    FIXTURE_CHECKER_SLOW="${query}"
    run_wrapper 2 "${expected}" "${expected}" 0
    mapfile -t timeout_calls < "${FIXTURE_TIMEOUT_CALLS}"
    [[ " ${timeout_calls[*]} " == *" checker:${query} "* ]] || fail
    [[ -e "${FIXTURE_CHECKER_CALLS}" && ! -e "${work}/reads" ]] || fail
  done
  unset FIXTURE_CHECKER_SLOW
  rm -f -- "${work}/bin/timeout"
  printf 'pin root checkout fixtures ok: 22\n'
}

pin_impersonation_fixtures() {
  local root work expected other_sha
  root="$(cd "${SCRIPT_DIR}/../.." && pwd)"
  work="$(mktemp -d "${root}/target/tmp/prd93-impersonation.XXXXXX")"
  work="$(cd "${work}" && pwd)"
  trap "rm -rf -- '${work}'" EXIT
  libra init "${work}/pin"
  mkdir -p "${work}/pin/scripts/deploy" "${work}/caller"
  cp "${root}/scripts/deploy/with-release-pins.sh" "${work}/pin/scripts/deploy/with-release-pins.sh"
  cp "${root}/scripts/deploy/release-root.sh" "${work}/pin/scripts/deploy/release-root.sh"
  python3 - "${work}/pin/scripts/deploy/with-release-pins.sh" "$(id -u)" <<'PY'
from pathlib import Path
import sys
path = Path(sys.argv[1])
lines = path.read_text(encoding="utf-8").splitlines()
matches = [index for index, line in enumerate(lines) if line.startswith('precheck_pin_root "${PIN_TOOL_ROOT}" 0 ')]
assert len(matches) == 1
lines[matches[0]] = lines[matches[0]].replace(' 0 ', f' {sys.argv[2]} ', 1)
matches = [index for index, line in enumerate(lines) if line.startswith('timeout --signal=TERM --kill-after=5s 45s "${ROOT_CHECKER}" --check-pin-path')]
assert len(matches) == 1
lines[matches[0]] = lines[matches[0]].replace("--expected-owner 0", f"--expected-owner {sys.argv[2]}")
matches = [index for index, line in enumerate(lines) if line.startswith('timeout --signal=TERM --kill-after=5s 45s "${ROOT_CHECKER}" --check-root')]
assert len(matches) == 1
lines[matches[0]] = lines[matches[0]].replace(" || fail", f" --expected-owner {sys.argv[2]} || fail")
path.write_text("\n".join(lines) + "\n", encoding="utf-8")
PY
  cat > "${work}/pin/scripts/deploy/gh-as.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
printf 'read\n' >> "${FAKE_READS}"
printf '%s\n' "${FAKE_PIN}"
SH
  cat > "${work}/pin/scripts/deploy/check-ci-green.sh" <<'SH'
#!/usr/bin/env bash
exit 99
SH
  cat > "${work}/pin/scripts/deploy/check-release-pins.sh" <<'SH'
#!/usr/bin/env bash
exit 99
SH
  printf 'fixture pread\n' > "${work}/pin/scripts/deploy/pread-token.py"
  chmod 0755 "${work}/pin/scripts/deploy/"*.sh
  (cd "${work}/pin" && libra config user.name "Orion Fixture" && libra config user.email "orion-fixture@localhost" && libra add scripts/deploy && libra commit -m "fixture pin impersonation" && libra switch --detach HEAD)
  expected="$(cd "${work}/pin" && libra rev-parse HEAD)"
  other_sha=0123456789abcdef0123456789abcdef01234567
  [[ "${other_sha}" != "${expected}" ]] || other_sha=fedcba9876543210fedcba9876543210fedcba98
  cp "${work}/pin/scripts/deploy/gh-as.sh" "${work}/gh-as.good"
  cp "${work}/pin/scripts/deploy/check-release-pins.sh" "${work}/checker.good"
  cp "${work}/pin/scripts/deploy/with-release-pins.sh" "${work}/wrapper.good"
  cat > "${work}/canary.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
: > "${FIXTURE_CANARY}"
exit 99
SH
  chmod 0755 "${work}/canary.sh"

  run_wrapper() {
    local expected_rc="$1" fake_sha="$2" rc
    rm -f -- "${work}/reads"
    set +e
    (cd "${work}/caller" && PIN_TOOL_ROOT="${work}/pin" ORION_EXPECTED_PIN_TOOL_SHA="${expected}" FAKE_READS="${work}/reads" FAKE_PIN="${fake_sha}" FIXTURE_CANARY="${work}/canary-called" "${work}/pin/scripts/deploy/with-release-pins.sh") >/dev/null 2>&1
    rc=$?
    set -e
    [[ "${rc}" == "${expected_rc}" ]] || fail
  }

  run_wrapper 0 "${expected}"
  [[ -e "${work}/reads" && ! -e "${work}/canary-called" ]] || fail
  mkdir -p "${work}/caller/scripts/deploy"
  for tool in gh-as.sh check-ci-green.sh check-release-pins.sh; do
    cp "${work}/canary.sh" "${work}/caller/scripts/deploy/${tool}"
  done
  run_wrapper 0 "${expected}"
  [[ -e "${work}/reads" && ! -e "${work}/canary-called" ]] || fail

  cp "${work}/gh-as.good" "${work}/pin/scripts/deploy/gh-as.sh"
  run_wrapper 2 "${other_sha}"
  [[ -e "${work}/reads" ]] || fail
  cp "${work}/gh-as.good" "${work}/pin/scripts/deploy/gh-as.sh"
  cat > "${work}/pin/scripts/deploy/check-release-pins.sh" <<'SH'
#!/usr/bin/env bash
exit 0
SH
  run_wrapper 2 "${expected}"
  [[ ! -e "${work}/reads" ]] || fail
  cp "${work}/checker.good" "${work}/pin/scripts/deploy/check-release-pins.sh"
  printf 'lying wrapper\n' >> "${work}/pin/scripts/deploy/with-release-pins.sh"
  run_wrapper 2 "${expected}"
  [[ ! -e "${work}/reads" ]] || fail
  cp "${work}/wrapper.good" "${work}/pin/scripts/deploy/with-release-pins.sh"

  cp "${root}/scripts/deploy/rotate-release-pin.sh" "${work}/pin/scripts/deploy/rotate-release-pin.sh"
  if (cd "${work}/caller" && FAKE_READS="${work}/reads" FAKE_PIN="${expected}" "${work}/pin/scripts/deploy/rotate-release-pin.sh" --new-root "${work}/pin" --expected-new-sha "${expected}" --pin-name ORION_PIN_TOOL_SHA) >/dev/null 2>&1; then
    fail
  fi
  [[ ! -e "${work}/reads" ]] || fail
  rm -f -- "${work}/pin/scripts/deploy/rotate-release-pin.sh"
  printf 'dirty\n' > "${work}/pin/untracked"
  run_wrapper 2 "${expected}"
  [[ ! -e "${work}/reads" ]] || fail
  rm -f -- "${work}/pin/untracked"
  chmod 0777 "${work}/pin"
  run_wrapper 2 "${expected}"
  [[ ! -e "${work}/reads" ]] || fail
  chmod 0755 "${work}/pin"
  printf 'pin impersonation fixtures ok: 8\n'
}

generic_root_fixtures() {
  local root work checker owner wrong_owner expected other_sha rc
  root="$(cd "${SCRIPT_DIR}/../.." && pwd)"
  work="$(mktemp -d "${root}/target/tmp/prd103-generic-root.XXXXXX")"
  work="$(cd "${work}" && pwd)"
  trap "rm -rf -- '${work}'" EXIT
  checker="${root}/scripts/deploy/release-root.sh"
  owner="$(id -u)"
  wrong_owner=$((owner + 1))
  other_sha=0123456789abcdef0123456789abcdef01234567
  export FIXTURE_CANARY="${work}/verifier-called"
  cat > "${work}/verifier.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
: > "${FIXTURE_CANARY}"
SH
  chmod 0755 "${work}/verifier.sh"
  libra clone "${root}" "${work}/valid"
  expected="$(cd "${work}/valid" && libra rev-parse HEAD)"
  [[ "${other_sha}" != "${expected}" ]] || other_sha=fedcba9876543210fedcba9876543210fedcba98
  (cd "${work}/valid" && libra switch --detach "${expected}")

  "${checker}" --check-root "${work}/valid" --expected-head "${expected}" --expected-owner "${owner}"
  "${work}/verifier.sh"
  [[ -e "${FIXTURE_CANARY}" ]] || fail

  reject_generic_root() {
    local result=0
    rm -f -- "${FIXTURE_CANARY}"
    "${checker}" --check-root "$1" --expected-head "$2" --expected-owner "$3" >/dev/null 2>&1 || result=$?
    if [[ "${result}" == 0 ]]; then
      "${work}/verifier.sh"
    fi
    [[ "${result}" == 2 && ! -e "${FIXTURE_CANARY}" ]] || fail
  }

  reject_registered_root() {
    local result=0
    (assert_root "$1" "$2") >/dev/null 2>&1 || result=$?
    [[ "${result}" == 2 ]] || fail
  }

  (assert_root "${work}/valid" "${expected}")
  # A configured branch header must not make a clean checkout appear dirty.
  (cd "${work}/valid" && libra config status.branch true)
  [[ -n "$(cd "${work}/valid" && libra status --short --untracked-files=normal)" ]] || fail
  [[ -z "$(cd "${work}/valid" && libra status --short --no-branch --untracked-files=normal)" ]] || fail
  "${checker}" --check-root "${work}/valid" --expected-head "${expected}" --expected-owner "${owner}"
  (assert_root "${work}/valid" "${expected}")
  (cd "${work}/valid" && libra config unset status.branch)
  reject_generic_root "${work}/valid" "${other_sha}" "${owner}"
  reject_registered_root "${work}/valid" "${other_sha}"
  printf 'dirty\n' > "${work}/valid/untracked"
  reject_generic_root "${work}/valid" "${expected}" "${owner}"
  reject_registered_root "${work}/valid" "${expected}"
  # The guard must override both status settings when untracked files are hidden.
  (cd "${work}/valid" && libra config status.branch true && libra config status.showUntrackedFiles no)
  [[ -z "$(cd "${work}/valid" && libra status --short --no-branch)" ]] || fail
  [[ -n "$(cd "${work}/valid" && libra status --short --no-branch --untracked-files=normal)" ]] || fail
  reject_generic_root "${work}/valid" "${expected}" "${owner}"
  reject_registered_root "${work}/valid" "${expected}"
  rm -f -- "${work}/valid/untracked"
  mkdir -p "${work}/valid/untracked-dir/nested"
  printf 'dirty\n' > "${work}/valid/untracked-dir/nested/file"
  [[ -n "$(cd "${work}/valid" && libra status --short --no-branch --untracked-files=normal)" ]] || fail
  reject_generic_root "${work}/valid" "${expected}" "${owner}"
  reject_registered_root "${work}/valid" "${expected}"
  rm -rf -- "${work}/valid/untracked-dir"
  mkdir -p "${work}/valid/scripts/deploy/untracked-dir/nested"
  printf 'dirty\n' > "${work}/valid/scripts/deploy/untracked-dir/nested/file"
  [[ -n "$(cd "${work}/valid" && libra status --short --no-branch --untracked-files=normal)" ]] || fail
  reject_generic_root "${work}/valid" "${expected}" "${owner}"
  reject_registered_root "${work}/valid" "${expected}"
  rm -rf -- "${work}/valid/scripts/deploy/untracked-dir"
  # Libra normal mode can hide an untracked metadata-only nested repository.
  mkdir -p "${work}/valid/nested-metadata/.libra"
  printf 'fixture\n' > "${work}/valid/nested-metadata/.libra/marker"
  [[ -z "$(cd "${work}/valid" && libra status --short --no-branch --untracked-files=normal)" ]] || fail
  [[ -n "$(cd "${work}/valid" && libra status --short --no-branch --untracked-files=all)" ]] || fail
  reject_generic_root "${work}/valid" "${expected}" "${owner}"
  reject_registered_root "${work}/valid" "${expected}"
  rm -rf -- "${work}/valid/nested-metadata"
  (cd "${work}/valid" && libra config unset status.showUntrackedFiles && libra config unset status.branch)
  cp "${work}/valid/scripts/deploy/release-root.sh" "${work}/original-root.sh"
  printf 'dirty\n' >> "${work}/valid/scripts/deploy/release-root.sh"
  reject_generic_root "${work}/valid" "${expected}" "${owner}"
  mv "${work}/original-root.sh" "${work}/valid/scripts/deploy/release-root.sh"
  (cd "${work}/valid" && libra switch main && [[ "$(libra rev-parse HEAD)" == "${expected}" ]])
  reject_generic_root "${work}/valid" "${expected}" "${owner}"
  reject_registered_root "${work}/valid" "${expected}"
  (cd "${work}/valid" && libra switch --detach "${expected}")
  ln -s "${work}/valid" "${work}/linked"
  reject_generic_root "${work}/linked" "${expected}" "${owner}"
  reject_generic_root "${work}/linked/" "${expected}" "${owner}"
  reject_registered_root "${work}/linked/" "${expected}"
  ln -s "${work}" "${work}/linked-ancestor"
  reject_generic_root "${work}/linked-ancestor/valid" "${expected}" "${owner}"
  reject_generic_root "${work}/valid" "${expected}" "${wrong_owner}"
  chmod 0777 "${work}/valid"
  reject_generic_root "${work}/valid" "${expected}" "${owner}"
  chmod 0755 "${work}/valid"
  mkdir "${work}/writable"
  mv "${work}/valid" "${work}/writable/valid"
  chmod 0777 "${work}/writable"
  reject_generic_root "${work}/writable/valid" "${expected}" "${owner}"
  ln -s "${work}/writable/valid" "${work}/linked-writable"
  reject_generic_root "${work}/linked-writable/" "${expected}" "${owner}"
  chmod 0755 "${work}/writable"
  mv "${work}/writable/valid" "${work}/valid"
  reject_generic_root "${work}/valid/" "${expected}" "${owner}"

  export FIXTURE_REAL_LIBRA FIXTURE_REAL_TIMEOUT
  FIXTURE_REAL_LIBRA="$(command -v libra)"
  FIXTURE_REAL_TIMEOUT="$(command -v timeout)"
  write_libra_failure_fixture "${work}/bin"
  export PATH="${work}/bin:${PATH}"
  export FIXTURE_LIBRA_FAILURE=status
  reject_generic_root "${work}/valid" "${expected}" "${owner}"
  reject_registered_root "${work}/valid" "${expected}"
  FIXTURE_LIBRA_FAILURE=symbolic-ref
  reject_generic_root "${work}/valid" "${expected}" "${owner}"
  reject_registered_root "${work}/valid" "${expected}"
  # Keep the production timeout contract, but shorten its duration in fixtures.
  cat > "${work}/bin/timeout" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
[[ "${1:-}" == --signal=TERM && "${2:-}" == --kill-after=5s && "${3:-}" == 30s ]] || exit 97
printf 'timeout\n' >> "${FIXTURE_TIMEOUT_CALLS}"
shift 3
exec "${FIXTURE_REAL_TIMEOUT}" --signal=TERM --kill-after=1s 0.1s "$@"
SH
  chmod 0755 "${work}/bin/timeout"
  export FIXTURE_TIMEOUT_CALLS="${work}/timeout-calls"
  FIXTURE_LIBRA_FAILURE=status-slow
  reject_generic_root "${work}/valid" "${expected}" "${owner}"
  reject_registered_root "${work}/valid" "${expected}"
  [[ "$(wc -l < "${FIXTURE_TIMEOUT_CALLS}")" == 2 ]] || fail
  rm -f -- "${work}/bin/timeout"
  unset FIXTURE_LIBRA_FAILURE
  printf 'registered root fixtures ok: 13\n'

  if [[ "${owner}" == 0 ]]; then
    "${checker}" --check-root "${work}/valid" --expected-head "${expected}"
  else
    rc=0
    "${checker}" --check-root "${work}/valid" --expected-head "${expected}" >/dev/null 2>&1 || rc=$?
    [[ "${rc}" == 2 ]] || fail
  fi
  printf 'generic root fixtures ok: 22\n'
}

command_contract() {
  local plan="$1"
  [[ -f "${plan}" ]] || fail
  python3 - "${plan}" <<'PY'
from pathlib import Path
import re
import shlex
import subprocess
import sys

EXEMPT = {"PRD-83", "PRD-86", "PRD-93", "PRD-97"}
OPERATOR = {"PRD-24", "PRD-17", "PRD-50"}
WRAPPER = '"${PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh"'


def validate_command(card, command):
    tokens = shlex.split(command, posix=True)
    assert len(tokens) == 5, f"{card}: expected five shell tokens"
    assert tokens[:4] == ["bash", "-euo", "pipefail", "-c"], f"{card}: invalid wrapper"
    script = tokens[4]
    if card not in EXEMPT:
        assert script.startswith(WRAPPER), f"{card}: missing fixed pin entrypoint"
    if card in OPERATOR:
        assert "--operator-root" in script, f"{card}: missing operator root"
    if card == "PRD-97":
        assert "ORION_EXPECTED_OPERATOR_TOOL_SHA" in script, f"{card}: missing operator SHA"
    inner = shlex.split(script, posix=True)
    for index, token in enumerate(inner):
        if token == "cat-file":
            assert index + 1 < len(inner) and inner[index + 1] == "-p", f"{card}: cat-file without -p"
    result = subprocess.run(["bash", "-n"], input=script, text=True, capture_output=True)
    if result.returncode != 0:
        raise RuntimeError(f"{card}: bash -n failed: {result.stderr}")


def expect_failure(card, command):
    try:
        validate_command(card, command)
    except (AssertionError, ValueError, RuntimeError):
        return
    raise AssertionError(f"negative command contract accepted: {card}")


text = Path(sys.argv[1]).read_text(encoding="utf-8")
card = None
commands = []
for line in text.splitlines():
    if re.match(r"^## ", line):
        card = None
    match = re.match(r"^### Task (PRD-[0-9]+):", line)
    if match:
        card = match.group(1)
    if card is not None:
        for command in re.findall(r"`(bash -euo pipefail -c '[^`\n]*)`", line):
            commands.append((card, command))

assert commands, "no authorized commands found"
for card, command in commands:
    validate_command(card, command)
expect_failure("PRD-93", "bash -euo pipefail -c 'unterminated")
expect_failure("PRD-93", "bash -euo pipefail -c")
expect_failure("PRD-93", "bash -euo pipefail -c 'libra cat-file deadbeef'")
expect_failure("PRD-24", "bash -euo pipefail -c '\"" + chr(36) + "{PIN_TOOL_ROOT}/scripts/deploy/with-release-pins.sh\"'")
print(f"command contract ok: {len(commands)}")
PY
}

MODE="${1:-}"
case "${MODE}" in
  --offline-fixtures)
    (( $# == 1 )) || fail
    offline_fixtures
    ;;
  --pin-root-path-fixtures)
    (( $# == 1 )) || fail
    pin_root_path_fixtures
    ;;
  --pin-root-checkout-fixtures)
    (( $# == 1 )) || fail
    pin_root_checkout_fixtures
    ;;
  --pin-impersonation-fixtures)
    (( $# == 1 )) || fail
    pin_impersonation_fixtures
    ;;
  --generic-root-fixtures)
    (( $# == 1 )) || fail
    generic_root_fixtures
    ;;
  --command-contract)
    (( $# == 2 )) || fail
    command_contract "$2"
    ;;
  --assert-gh-as)
    (( $# == 1 )) || fail
    assert_registered_tool ORION_GH_AS_SHA scripts/deploy/gh-as.sh
    ;;
  --assert-ci-green)
    (( $# == 1 )) || fail
    assert_registered_tool ORION_CI_GREEN_SHA scripts/deploy/check-ci-green.sh
    ;;
  --authorized)
    (( $# == 1 )) || fail
    assert_registered_tool ORION_GH_AS_SHA scripts/deploy/gh-as.sh
    assert_registered_tool ORION_CI_GREEN_SHA scripts/deploy/check-ci-green.sh
    ;;
  *)
    fail
    ;;
esac
