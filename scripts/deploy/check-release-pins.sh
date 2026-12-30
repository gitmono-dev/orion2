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
if [[ -n "${FIXTURE_LIBRA_CALLS:-}" ]]; then
  printf '%s|%s\n' "$(pwd -P)" "${1:-}" >> "${FIXTURE_LIBRA_CALLS}"
fi
if [[ "${FIXTURE_LIBRA_FAILURE:-}" == status-clean && "${1:-}" == status ]]; then
  exit 0
fi
if [[ "${FIXTURE_LIBRA_FAILURE:-}" == "${1:-}-slow" ]]; then
  exec "${FIXTURE_REAL_SLEEP:-sleep}" 60
fi
if [[ "${FIXTURE_LIBRA_FAILURE:-}" == "${1:-}" ]]; then
  exit 128
fi
exec "${FIXTURE_REAL_LIBRA}" "$@"
SH
  chmod 0755 "${bin}/libra"
}

# Replace the wrapper's production owner literals with an explicit fixture UID.
patch_wrapper_owner() {
  python3 - "$1" "$2" <<'PY'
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
  patch_wrapper_owner "${work}/pin/scripts/deploy/with-release-pins.sh" "$(id -u)"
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
  (cd "${work}/pin" && libra config user.name "Orion Fixture" && libra config user.email "orion-fixture@localhost" && libra add scripts/deploy && { [[ ! -f .libraignore ]] || libra add .libraignore; } && libra commit -m "fixture pin checkout" && libra switch --detach HEAD)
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
  patch_wrapper_owner "${work}/pin/scripts/deploy/with-release-pins.sh" "$(id -u)"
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
  (cd "${work}/pin" && libra config user.name "Orion Fixture" && libra config user.email "orion-fixture@localhost" && libra add scripts/deploy && { [[ ! -f .libraignore ]] || libra add .libraignore; } && libra commit -m "fixture pin impersonation" && libra switch --detach HEAD)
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
  local root work checker owner wrong_owner expected cloned_branch other_sha rc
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
  # PR checkouts use ci-head. Reattach to the branch the clone actually selected.
  cloned_branch="$(cd "${work}/valid" && libra symbolic-ref --short HEAD)"
  [[ -n "${cloned_branch}" && "${cloned_branch}" != -* ]] || fail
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
  (cd "${work}/valid" && libra switch "${cloned_branch}" && [[ "$(libra rev-parse HEAD)" == "${expected}" ]])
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

# Run PRD-93's registered rotation and resolution commands against fixture roots.
legacy_rotation_fixtures() {
  local plan="$1" root work uid bash_bin real_libra real_timeout real_sleep real_rm old_root new_root
  local old_dir new_dir old_sha new_sha other_sha mode query tool R S C rfd vfd ofd dfd closed_fd count=0
  local get api set_new set_old py_old py_new old_read old_variable new_read ci ci_read
  local wrap_new wrap_old path_check head_check settle_wait gap_wait
  local -a forward_trace reverse_trace source_reads new_verify old_verify
  [[ -f "${plan}" ]] || fail
  root="$(cd "${SCRIPT_DIR}/../.." && pwd)"
  work="$(mktemp -d "${root}/target/tmp/prd93-legacy-rotation.XXXXXX")"
  # The commands compare canonical paths, so fixture paths must be physical.
  work="$(cd "${work}" && pwd -P)"
  trap "rm -rf -- '${work}'" EXIT
  uid="$(id -u)"
  bash_bin="$(command -v bash)"
  real_libra="$(command -v libra)"
  real_timeout="$(command -v timeout)"
  real_sleep="$(command -v sleep)"
  real_rm="$(command -v rm)"
  R="${work}/scripts/rotate.sh"
  S="${work}/scripts/resolve.sh"
  C="${work}/caller"
  mkdir -p "${work}/bin" "${work}/tmp" "${work}/roots" "${work}/scripts" "${C}/scripts/deploy"

  # Execute the card text itself; only the owner and deadline literals are lowered.
  python3 - "${plan}" "${work}/scripts" "${uid}" <<'PY'
from pathlib import Path
import re
import shlex
import sys

plan, out, uid = Path(sys.argv[1]), Path(sys.argv[2]), int(sys.argv[3])
prefixes = {
    "cmd=rotate": "cmd=rotate; owner=0; deadline=900; umask 077; ",
    "cmd=resolve": "cmd=resolve; owner=0; settle=120; gap=10; umask 077; ",
}
card = None
found = {}
for line in plan.read_text(encoding="utf-8").splitlines():
    if re.match(r"^## ", line):
        card = None
    match = re.match(r"^### Task (PRD-[0-9]+):", line)
    if match:
        card = match.group(1)
    if card != "PRD-93":
        continue
    for command in re.findall(r"`(bash -euo pipefail -c '[^`\n]*)`", line):
        tokens = shlex.split(command, posix=True)
        assert len(tokens) == 5 and tokens[:4] == ["bash", "-euo", "pipefail", "-c"], "wrapper"
        name = tokens[4].split(";", 1)[0]
        assert name in prefixes and name not in found, name
        assert tokens[4].startswith(prefixes[name]), name
        found[name] = tokens[4]
assert sorted(found) == sorted(prefixes), sorted(found)


def lower(script, old, new):
    assert script.count(old) == 1, old
    return script.replace(old, new)


def gate(script):
    start = script.index("bl() {")
    forward = script.index("if [[ $M == forward ]]; then [[ $NEW")
    return script[start:script.index("; fi; ", forward)]


# Both commands must authenticate the roots with the same gate text.
assert gate(found["cmd=rotate"]) == gate(found["cmd=resolve"]), "gate"
rotate = lower(found["cmd=rotate"], "; owner=0; ", f"; owner={uid}; ")
resolve = lower(found["cmd=resolve"], "; owner=0; ", f"; owner={uid}; ")
variants = {
    "rotate.sh": rotate,
    "rotate-deadline0.sh": lower(rotate, "; deadline=900; ", "; deadline=0; "),
    "rotate-deadline3.sh": lower(rotate, "; deadline=900; ", "; deadline=3; "),
    "rotate-owner.sh": lower(found["cmd=rotate"], "; owner=0; ", f"; owner={uid + 1}; "),
    "resolve.sh": resolve,
}
for name, script in variants.items():
    (out / name).write_text(script, encoding="utf-8")
PY

  cat > "${work}/canary.sh" <<'SH'
#!/usr/bin/env bash
: > "${FIXTURE_CANARY}"
exit 99
SH
  chmod 0755 "${work}/canary.sh"
  for tool in gh-as.sh check-ci-green.sh with-release-pins.sh check-release-pins.sh release-root.sh; do
    cp "${work}/canary.sh" "${C}/scripts/deploy/${tool}"
  done
  for tool in libra timeout gh; do
    cp "${work}/canary.sh" "${C}/${tool}"
  done

  old_root="${work}/roots/old"
  new_root="${work}/roots/new"
  old_dir="${old_root}/scripts/deploy"
  new_dir="${new_root}/scripts/deploy"
  libra init "${old_root}" >/dev/null
  libra init "${new_root}" >/dev/null
  mkdir -p "${old_dir}" "${new_dir}"
  # The old root uses this checkout's copies, which must equal the registered pin's blobs.
  cp "${root}/scripts/deploy/gh-as.sh" "${root}/scripts/deploy/check-ci-green.sh" "${root}/scripts/deploy/pread-token.py" "${old_dir}/"
  cat > "${old_dir}/with-release-pins.sh" <<'SH'
#!/usr/bin/env bash
# Command path of the registered old wrapper, which predates release-root.sh.
set -euo pipefail
umask 077

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
SHA_PATTERN='^[0-9a-f]{40}$'

fail() {
  printf 'release pin authorization rejected\n' >&2
  exit 2
}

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
SH
  cp "${work}/canary.sh" "${old_dir}/check-release-pins.sh"
  cp "${root}/scripts/deploy/with-release-pins.sh" "${root}/scripts/deploy/release-root.sh" "${root}/scripts/deploy/gh-as.sh" "${root}/scripts/deploy/pread-token.py" "${new_dir}/"
  patch_wrapper_owner "${new_dir}/with-release-pins.sh" "${uid}"
  cp "${work}/canary.sh" "${new_dir}/check-ci-green.sh"
  cp "${work}/canary.sh" "${new_dir}/check-release-pins.sh"
  chmod 0755 "${old_dir}/"*.sh "${new_dir}/"*.sh
  for tool in "${old_root}" "${new_root}"; do
    (cd "${tool}" && libra config user.name "Orion Fixture" && libra config user.email "orion-fixture@localhost" && libra add scripts/deploy && { [[ ! -f .libraignore ]] || libra add .libraignore; } && libra commit -m "fixture rotation root" && libra switch --detach HEAD) >/dev/null
  done
  old_sha="$(cd "${old_root}" && libra rev-parse HEAD)"
  new_sha="$(cd "${new_root}" && libra rev-parse HEAD)"
  other_sha=0123456789abcdef0123456789abcdef01234567
  [[ "${other_sha}" != "${old_sha}" && "${other_sha}" != "${new_sha}" ]] || other_sha=fedcba9876543210fedcba9876543210fedcba98
  for tool in gh-as.sh:982d443a2073516f6496ed645228a44788a22bfc check-ci-green.sh:ec912fe6c4d765a800870aa7208b7347fa3afbd0 pread-token.py:be3a375f91e25d9ddc0f8cc73295f69c7a01f632; do
    if [[ "$(cd "${old_root}" && libra ls-tree --format '%(objectname)' HEAD "scripts/deploy/${tool%%:*}")" != "${tool#*:}" ]]; then
      printf 'legacy rotation fixture failed: %s differs from the registered pin\n' "${tool%%:*}" >&2
      fail
    fi
  done

  write_libra_failure_fixture "${work}/bin"
  # Accept only the bounded forms used by the commands and the pinned helpers.
  cat > "${work}/bin/timeout" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
if [[ "${1:-}" == --signal=TERM && "${2:-}" == --kill-after=5s ]]; then
  case "${3:-} ${4:-}" in
    "30s libra"|"30s "*/scripts/deploy/gh-as.sh|"45s "*/scripts/deploy/check-ci-green.sh|"45s "*/scripts/deploy/release-root.sh|"300s "*/scripts/deploy/with-release-pins.sh) ;;
    *)
      printf '%s\n' "$*" >> "${FIXTURE_TIMEOUT_REJECTS}"
      exit 97
      ;;
  esac
  printf '%s|%s|%s\n' "$3" "$4" "${5:-}" >> "${FIXTURE_TIMEOUT_CALLS}"
  short=''
  if [[ "$4" == libra && "${FIXTURE_LIBRA_FAILURE:-}" == "${5:-}-slow" ]]; then
    short=0.2s
  elif [[ "$4" == */gh-as.sh && "${FIXTURE_SHORT:-}" == gh ]]; then
    short=3s
  elif [[ "$4" == */check-ci-green.sh && "${FIXTURE_SHORT:-}" == ci ]]; then
    short=3s
  fi
  if [[ -n "${short}" ]]; then
    shift 3
    exec "${FIXTURE_REAL_TIMEOUT}" --signal=TERM --kill-after=1s "${short}" "$@"
  fi
  exec "${FIXTURE_REAL_TIMEOUT}" "$@"
fi
if [[ "${1:-}" == 5 && "${2:-}" == python3 && "${3:-}" == */scripts/deploy/pread-token.py ]]; then
  printf '5|python3|%s\n' "$3" >> "${FIXTURE_TIMEOUT_CALLS}"
  exec "${FIXTURE_REAL_TIMEOUT}" "$@"
fi
if [[ "${1:-}" == 30 && "${2:-}" == */scripts/deploy/gh-as.sh ]]; then
  printf '30|%s|%s\n' "$2" "${3:-}" >> "${FIXTURE_TIMEOUT_CALLS}"
  exec "${FIXTURE_REAL_TIMEOUT}" "$@"
fi
printf '%s\n' "$*" >> "${FIXTURE_TIMEOUT_REJECTS}"
exit 97
SH
  # Model the production Environment variable and the CI run lookup.
  cat > "${work}/bin/gh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
case "${GH_TOKEN:-}" in
  fixture-read-token) role=read ;;
  fixture-variable-token) role=variable ;;
  *) exit 90 ;;
esac
[[ "${GH_REPO:-}" == gitmono-dev/orion2 && "${GH_HOST:-}" == github.com ]] || exit 91
# gh-as places its configuration directory in the command's private TMPDIR.
private="$(dirname -- "${GH_CONFIG_DIR:-/}")"
[[ "$(dirname -- "${private}")" == "${FIXTURE_TMP}" && "$(stat -c '%a' -- "${private}")" == 700 ]] || exit 92
printf '%s\n' "${private}" >> "${FIXTURE_PRIVATE_DIRS}"
# Each child sees only its own role descriptor and variable.
if [[ "${role}" == read ]]; then
  [[ -e "/proc/self/fd/${FIXTURE_READ_FD}" && ! -e "/proc/self/fd/${FIXTURE_VARIABLE_FD}" && -z "${ORION_RELEASE_VARIABLE_TOKEN_FD+x}" ]] || exit 93
else
  [[ -e "/proc/self/fd/${FIXTURE_VARIABLE_FD}" && ! -e "/proc/self/fd/${FIXTURE_READ_FD}" && -z "${ORION_RELEASE_READ_TOKEN_FD+x}" ]] || exit 93
fi
[[ -z "${ORION_RELEASE_DISPATCH_TOKEN_FD+x}" ]] || exit 93
printf '%s|%s\n' "${role}" "$*" >> "${FIXTURE_GH_CALLS}"
case "${role}|$*" in
  "read|variable get ORION_PIN_TOOL_SHA --env production")
    index="$(wc -l < "${FIXTURE_READS}")"
    printf 'read\n' >> "${FIXTURE_READS}"
    IFS=, read -r -a plan <<< "${FIXTURE_READ_PLAN:-}"
    action="${plan[index]:-ok}"
    case "${action}" in
      ok) cat "${FIXTURE_STATE}" ;;
      late)
        "${FIXTURE_REAL_SLEEP}" 5
        cat "${FIXTURE_STATE}"
        ;;
      fail) exit 1 ;;
      slow) exec "${FIXTURE_REAL_SLEEP}" 8 ;;
      value:*) printf '%s\n' "${action#value:}" ;;
      *) exit 94 ;;
    esac
    ;;
  "variable|variable set ORION_PIN_TOOL_SHA --env production --body "*)
    case "${FIXTURE_WRITE:-ok}" in
      ok|applied-fail|applied-slow) printf '%s\n' "$7" > "${FIXTURE_STATE}" ;;
      fail|slow) ;;
      *) exit 94 ;;
    esac
    if [[ "${FIXTURE_AFTER_WRITE:-}" == dirty-new ]]; then
      printf 'dirty\n' > "${FIXTURE_NEW_ROOT}/untracked"
    fi
    case "${FIXTURE_WRITE:-ok}" in
      fail|applied-fail) exit 1 ;;
      slow|applied-slow) exec "${FIXTURE_REAL_SLEEP}" 8 ;;
    esac
    ;;
  "read|api --method GET repos/gitmono-dev/orion2/actions/runs?head_sha="*"&branch=main&event=push&per_page=2")
    sha="${4#*head_sha=}"
    sha="${sha%%&*}"
    status=completed
    conclusion='"success"'
    case "${FIXTURE_CI:-ok}" in
      ok) ;;
      running)
        status=in_progress
        conclusion=null
        ;;
      late) "${FIXTURE_REAL_SLEEP}" 5 ;;
      fail) exit 1 ;;
      slow) exec "${FIXTURE_REAL_SLEEP}" 8 ;;
      *) exit 94 ;;
    esac
    printf '{"workflow_runs":[{"id":4242,"head_sha":"%s","head_branch":"main","event":"push","name":"orion2 CI","status":"%s","conclusion":%s}]}\n' "${sha}" "${status}" "${conclusion}"
    ;;
  *)
    exit 95
    ;;
esac
SH
  # The resolution waits are recorded in the tool trace instead of elapsing.
  cat > "${work}/bin/sleep" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
printf 'sleep|%s\n' "$*" >> "${FIXTURE_TIMEOUT_CALLS}"
SH
  # Model a failed removal of the command's private directory after removing it.
  cat > "${work}/bin/rm" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
"${FIXTURE_REAL_RM}" "$@"
if [[ "${FIXTURE_RM:-}" == fail && "$(dirname -- "${!#}")" == "${FIXTURE_TMP}" ]]; then
  printf '%s\n' "${!#}" >> "${FIXTURE_RM_FAILED}"
  exit 1
fi
SH
  chmod 0755 "${work}/bin/timeout" "${work}/bin/gh" "${work}/bin/sleep" "${work}/bin/rm"

  # Fixture descriptors hold non-credential strings that select the fake role.
  printf 'fixture-read-token' > "${work}/read-token"
  printf 'fixture-variable-token' > "${work}/variable-token"
  printf 'fixture-read-token' > "${work}/shared-token"
  chmod 0644 "${work}/shared-token"
  : > "${work}/empty-env"
  exec {rfd}< "${work}/read-token"
  exec {vfd}< "${work}/variable-token"
  # This number stays closed except while a single-case descriptor is open.
  exec {closed_fd}< /dev/null
  exec {closed_fd}<&-

  rotation_failed() {
    printf 'legacy rotation fixture failed: %s\n' "$1" >&2
    fail
  }

  rotation_case() {
    local label="$1" expected_rc="$2" script="$3" cwd="$4" item name rc=0
    local -a assignments=()
    local -A vars=(
      [PATH]="${work}/bin:${PATH}"
      [HOME]="${HOME:-${work}}"
      [TMPDIR]="${work}/tmp"
      [ORION_PREVIOUS_PIN_TOOL_SHA]="${old_sha}"
      [ORION_EXPECTED_PIN_TOOL_SHA]="${new_sha}"
      [ORION_PIN_ROTATION_MODE]=forward
      [PRD86_TOOL_ROOT]="${old_root}"
      [PIN_TOOL_ROOT]="${new_root}"
      [ORION_RELEASE_READ_TOKEN_FD]="${rfd}"
      [ORION_RELEASE_VARIABLE_TOKEN_FD]="${vfd}"
      [FIXTURE_READ_FD]="${rfd}"
      [FIXTURE_VARIABLE_FD]="${vfd}"
      [FIXTURE_REAL_LIBRA]="${real_libra}"
      [FIXTURE_REAL_TIMEOUT]="${real_timeout}"
      [FIXTURE_REAL_SLEEP]="${real_sleep}"
      [FIXTURE_REAL_RM]="${real_rm}"
      [FIXTURE_RM_FAILED]="${work}/rm-failed"
      [FIXTURE_TIMEOUT_CALLS]="${work}/timeout-calls"
      [FIXTURE_TIMEOUT_REJECTS]="${work}/timeout-rejects"
      [FIXTURE_LIBRA_CALLS]="${work}/libra-calls"
      [FIXTURE_GH_CALLS]="${work}/gh-calls"
      [FIXTURE_READS]="${work}/reads"
      [FIXTURE_STATE]="${work}/state"
      [FIXTURE_PRIVATE_DIRS]="${work}/private-dirs"
      [FIXTURE_TMP]="${work}/tmp"
      [FIXTURE_CANARY]="${work}/canary-called"
      [FIXTURE_NEW_ROOT]="${new_root}"
    )
    shift 4
    # The resolution command receives no variable-role descriptor.
    if [[ "${script}" == "${S}" ]]; then
      unset 'vars[ORION_RELEASE_VARIABLE_TOKEN_FD]'
    fi
    for item in "$@"; do
      if [[ "${item}" == -* ]]; then
        unset "vars[${item#-}]"
      else
        vars["${item%%=*}"]="${item#*=}"
      fi
    done
    for name in "${!vars[@]}"; do
      assignments+=("${name}=${vars[${name}]}")
    done
    for name in timeout-calls timeout-rejects libra-calls gh-calls reads private-dirs rm-failed; do
      : > "${work}/${name}"
    done
    rm -f -- "${work}/canary-called"
    (
      cd "${cwd}" || exit 96
      if [[ "${script}" == "${S}" ]]; then
        exec {vfd}<&-
      fi
      exec env -i "${assignments[@]}" "${bash_bin}" -euo pipefail -c "$(<"${script}")"
    ) > "${work}/out" 2> "${work}/err" || rc=$?
    [[ "${rc}" == "${expected_rc}" ]] || rotation_failed "${label}: exit ${rc}"
    [[ ! -e "${work}/canary-called" && ! -s "${work}/timeout-rejects" ]] || rotation_failed "${label}: unexpected tool"
    while IFS= read -r name; do
      [[ ! -e "${name}" ]] || rotation_failed "${label}: private directory remains"
    done < "${work}/private-dirs"
    [[ -z "$(find "${work}/tmp" -mindepth 1 -maxdepth 1)" ]] || rotation_failed "${label}: temporary files remain"
    count=$((count + 1))
  }

  rotation_trace() {
    local label="$1"
    shift
    [[ "$(grep -v '^30s|libra|' "${work}/timeout-calls" || true)" == "$(printf '%s\n' "$@")" ]] || rotation_failed "${label}: tool trace"
  }

  rotation_gh() {
    local label="$1"
    shift
    [[ "$(<"${work}/gh-calls")" == "$(printf '%s\n' "$@")" ]] || rotation_failed "${label}: GitHub calls"
  }

  # Every Libra query must be bounded except the given number of direct checker queries.
  rotation_bounded() {
    local bounded
    bounded="$(grep -c '^30s|libra|' "${work}/timeout-calls" || true)"
    [[ "$(wc -l < "${work}/libra-calls")" == "$((bounded + $2))" ]] || rotation_failed "$1: unbounded Libra query"
  }

  rotation_state() {
    [[ "$(<"${work}/state")" == "$2" ]] || rotation_failed "$1: registered value"
  }

  rotation_set() {
    printf '%s\n' "$1" > "${work}/state"
  }

  rotation_stdout() {
    local label="$1"
    shift
    [[ "$(<"${work}/out")" == "$(printf '%s\n' "$@")" ]] || rotation_failed "${label}: output"
  }

  rotation_stderr() {
    grep -Fxq -- "$2" "${work}/err" || rotation_failed "$1: diagnostic"
  }

  rotation_quiet() {
    [[ ! -s "${work}/err" ]] || rotation_failed "$1: diagnostic"
  }

  rotation_no_wrapper() {
    ! grep -Fq -- with-release-pins.sh "${work}/timeout-calls" || rotation_failed "$1: wrapper ran"
  }

  # Reverse mode runs every tool and Libra query in the old root only.
  rotation_old_only() {
    ! grep -Fq -- "${new_root}" "${work}/timeout-calls" "${work}/libra-calls" || rotation_failed "$1: new root used"
    grep -Fq -- "${old_root}|" "${work}/libra-calls" || rotation_failed "$1: Libra directory trace"
  }

  rotation_cleanup_failed() {
    [[ -s "${work}/rm-failed" ]] || rotation_failed "$1: cleanup failure not simulated"
  }

  rotation_refused() {
    local label="$1" script="$2" cwd="$3" message='release pin rotation refused before write' before
    shift 3
    [[ "${script}" != "${S}" ]] || message='release pin resolution refused'
    before="$(<"${work}/state")"
    rotation_case "${label}" 2 "${script}" "${cwd}" "$@"
    rotation_gh "${label}"
    rotation_trace "${label}"
    rotation_bounded "${label}" 0
    rotation_state "${label}" "${before}"
    rotation_stdout "${label}"
    rotation_stderr "${label}" "${message}"
  }

  rotation_unwritten() {
    rotation_state "$1" "$2"
    rotation_stdout "$1"
    rotation_stderr "$1" 'release pin rotation refused before write'
    rotation_no_wrapper "$1"
  }

  rotation_unsure() {
    rotation_stdout "$1" "release pin write attempted: $2"
    rotation_stderr "$1" 'release pin state indeterminate; run the read-only resolution command after this command has exited'
    rotation_no_wrapper "$1"
  }

  rotation_unresolved() {
    rotation_stdout "$1"
    rotation_stderr "$1" 'release pin state unresolved; no release; escalate'
    rotation_no_wrapper "$1"
  }

  get='read|variable get ORION_PIN_TOOL_SHA --env production'
  api="read|api --method GET repos/gitmono-dev/orion2/actions/runs?head_sha=${new_sha}&branch=main&event=push&per_page=2"
  set_new="variable|variable set ORION_PIN_TOOL_SHA --env production --body ${new_sha}"
  set_old="variable|variable set ORION_PIN_TOOL_SHA --env production --body ${old_sha}"
  py_old="5|python3|${old_dir}/pread-token.py"
  py_new="5|python3|${new_dir}/pread-token.py"
  old_read="30s|${old_dir}/gh-as.sh|read"
  old_variable="30s|${old_dir}/gh-as.sh|variable"
  new_read="30s|${new_dir}/gh-as.sh|read"
  ci="45s|${old_dir}/check-ci-green.sh|${new_sha}"
  ci_read="30|${old_dir}/gh-as.sh|read"
  wrap_new="300s|${new_dir}/with-release-pins.sh|"
  wrap_old="300s|${old_dir}/with-release-pins.sh|"
  path_check="45s|${new_dir}/release-root.sh|--check-pin-path"
  head_check="45s|${new_dir}/release-root.sh|--check-root"
  settle_wait='sleep|120'
  gap_wait='sleep|10'
  new_verify=("${wrap_new}" "${path_check}" "${head_check}" "${new_read}" "${py_new}")
  old_verify=("${wrap_old}" "${ci_read}" "${py_old}")
  forward_trace=("${ci}" "${ci_read}" "${py_old}" "${old_read}" "${py_old}" "${old_variable}" "${py_old}" "${old_read}" "${py_old}" "${new_verify[@]}")
  reverse_trace=("${old_read}" "${py_old}" "${old_variable}" "${py_old}" "${old_read}" "${py_old}" "${old_verify[@]}")
  # The resolution waits 120 seconds before the first read and 10 seconds before each later read.
  source_reads=("${settle_wait}" "${old_read}" "${py_old}" "${gap_wait}" "${old_read}" "${py_old}" "${gap_wait}" "${old_read}" "${py_old}")

  # Forward rotation runs only old-root helpers until the read-back confirms the target.
  rotation_set "${old_sha}"
  rotation_case forward 0 "${R}" "${C}"
  rotation_gh forward "${api}" "${get}" "${set_new}" "${get}" "${get}"
  rotation_trace forward "${forward_trace[@]}"
  rotation_bounded forward 2
  rotation_state forward "${new_sha}"
  rotation_stdout forward "release pin write attempted: ${new_sha}" "release pin rotation complete: ${new_sha}"
  rotation_quiet forward
  [[ -s "${work}/private-dirs" ]] || rotation_failed "forward: private directory"
  # Reverse rotation never reads the new root.
  rotation_case reverse 0 "${R}" "${C}" ORION_PIN_ROTATION_MODE=reverse -PIN_TOOL_ROOT
  rotation_gh reverse "${get}" "${set_old}" "${get}" "${get}"
  rotation_trace reverse "${reverse_trace[@]}"
  rotation_bounded reverse 0
  rotation_state reverse "${old_sha}"
  rotation_stdout reverse "release pin write attempted: ${old_sha}" "release pin rotation complete: ${old_sha}"
  rotation_quiet reverse
  # A failed removal of the private directory does not change the exit status.
  rotation_case cleanup-failed 0 "${R}" "${C}" FIXTURE_RM=fail
  rotation_cleanup_failed cleanup-failed
  rotation_gh cleanup-failed "${api}" "${get}" "${set_new}" "${get}" "${get}"
  rotation_trace cleanup-failed "${forward_trace[@]}"
  rotation_state cleanup-failed "${new_sha}"
  rotation_stdout cleanup-failed "release pin write attempted: ${new_sha}" "release pin rotation complete: ${new_sha}"
  rotation_quiet cleanup-failed
  rotation_set "${old_sha}"

  # Input, descriptor and environment refusals occur before any GitHub call.
  rotation_refused missing-source "${R}" "${C}" -ORION_PREVIOUS_PIN_TOOL_SHA
  rotation_refused uppercase-target "${R}" "${C}" "ORION_EXPECTED_PIN_TOOL_SHA=${new_sha^^}"
  rotation_refused same-target "${R}" "${C}" "ORION_EXPECTED_PIN_TOOL_SHA=${old_sha}"
  rotation_refused missing-mode "${R}" "${C}" -ORION_PIN_ROTATION_MODE
  rotation_refused both-mode "${R}" "${C}" ORION_PIN_ROTATION_MODE=both
  rotation_refused missing-variable-fd "${R}" "${C}" -ORION_RELEASE_VARIABLE_TOKEN_FD
  rotation_refused shared-fd "${R}" "${C}" "ORION_RELEASE_VARIABLE_TOKEN_FD=${rfd}"
  rotation_refused low-fd "${R}" "${C}" ORION_RELEASE_READ_TOKEN_FD=2
  rotation_refused padded-fd "${R}" "${C}" "ORION_RELEASE_READ_TOKEN_FD=0${rfd}"
  rotation_refused closed-fd "${R}" "${C}" "ORION_RELEASE_VARIABLE_TOKEN_FD=${closed_fd}"
  exec {ofd}< "${work}/shared-token"
  rotation_refused readable-fd "${R}" "${C}" "ORION_RELEASE_READ_TOKEN_FD=${ofd}"
  exec {ofd}<&-
  exec {dfd}< "${work}/read-token"
  rotation_refused same-file-fd "${R}" "${C}" "ORION_RELEASE_VARIABLE_TOKEN_FD=${dfd}"
  exec {dfd}<&-
  rotation_refused dispatch-fd "${R}" "${C}" "ORION_RELEASE_DISPATCH_TOKEN_FD=${rfd}"
  rotation_refused bash-env "${R}" "${C}" "BASH_ENV=${work}/empty-env"
  rotation_refused gh-token "${R}" "${C}" GH_TOKEN=
  rotation_refused github-token "${R}" "${C}" GITHUB_TOKEN=fixture
  rotation_refused imported-function "${R}" "${C}" 'BASH_FUNC_timeout%%=() { : > "${FIXTURE_CANARY}"; }'
  rotation_refused shell-options "${R}" "${C}" SHELLOPTS=xtrace
  rotation_refused python-path "${R}" "${C}" "PYTHONPATH=${C}"
  rotation_refused preload "${R}" "${C}" LD_PRELOAD=

  # Root identity and permission refusals.
  rotation_refused same-root "${R}" "${C}" "PIN_TOOL_ROOT=${old_root}"
  rotation_refused relative-root "${R}" "${work}" PRD86_TOOL_ROOT=roots/old
  ln -s "${old_root}" "${work}/old-link"
  rotation_refused linked-root "${R}" "${C}" "PRD86_TOOL_ROOT=${work}/old-link"
  rotation_refused dotted-root "${R}" "${C}" "PRD86_TOOL_ROOT=${C}/../roots/old"
  rotation_refused trailing-slash "${R}" "${C}" "PIN_TOOL_ROOT=${new_root}/"
  rotation_refused old-cwd "${R}" "${old_root}"
  rotation_refused new-cwd "${R}" "${new_root}"
  rotation_refused wrong-owner "${work}/scripts/rotate-owner.sh" "${C}"
  chmod 0777 "${work}/roots"
  rotation_refused writable-ancestor "${R}" "${C}"
  chmod 0700 "${work}/roots"
  mode="$(stat -c '%a' -- "${new_root}")"
  chmod 0770 "${new_root}"
  rotation_refused writable-root "${R}" "${C}"
  chmod "${mode}" "${new_root}"

  # Checkout refusals; reverse still authenticates the old root.
  printf 'dirty\n' > "${old_root}/untracked"
  rotation_refused dirty-old "${R}" "${C}"
  rotation_refused dirty-old-reverse "${R}" "${C}" ORION_PIN_ROTATION_MODE=reverse -PIN_TOOL_ROOT
  rm -f -- "${old_root}/untracked"
  printf 'dirty\n' > "${new_root}/untracked"
  rotation_refused dirty-new "${R}" "${C}"
  rm -f -- "${new_root}/untracked"
  (cd "${old_root}" && libra switch main) >/dev/null
  rotation_refused attached-old "${R}" "${C}"
  (cd "${old_root}" && libra switch --detach "${old_sha}") >/dev/null
  (cd "${new_root}" && libra switch main) >/dev/null
  rotation_refused attached-new "${R}" "${C}"
  (cd "${new_root}" && libra switch --detach "${new_sha}") >/dev/null
  rotation_refused other-source "${R}" "${C}" "ORION_PREVIOUS_PIN_TOOL_SHA=${other_sha}"
  rotation_refused other-target "${R}" "${C}" "ORION_EXPECTED_PIN_TOOL_SHA=${other_sha}"

  # Content refusals hold even when status falsely reports a clean checkout.
  cp "${old_dir}/gh-as.sh" "${work}/good-tool"
  cp "${work}/canary.sh" "${old_dir}/gh-as.sh"
  rotation_refused modified-old-gh-as "${R}" "${C}" FIXTURE_LIBRA_FAILURE=status-clean
  cp "${work}/good-tool" "${old_dir}/gh-as.sh"
  cp "${old_dir}/pread-token.py" "${work}/good-tool"
  printf '# changed\n' >> "${old_dir}/pread-token.py"
  rotation_refused modified-old-pread "${R}" "${C}" FIXTURE_LIBRA_FAILURE=status-clean
  cp "${work}/good-tool" "${old_dir}/pread-token.py"
  cp "${old_dir}/with-release-pins.sh" "${work}/good-tool"
  cp "${work}/canary.sh" "${old_dir}/with-release-pins.sh"
  rotation_refused modified-old-wrapper "${R}" "${C}" FIXTURE_LIBRA_FAILURE=status-clean ORION_PIN_ROTATION_MODE=reverse -PIN_TOOL_ROOT
  cp "${work}/good-tool" "${old_dir}/with-release-pins.sh"
  cp "${new_dir}/with-release-pins.sh" "${work}/good-tool"
  cp "${work}/canary.sh" "${new_dir}/with-release-pins.sh"
  rotation_refused modified-new-wrapper "${R}" "${C}" FIXTURE_LIBRA_FAILURE=status-clean
  cp "${work}/good-tool" "${new_dir}/with-release-pins.sh"
  cp "${new_dir}/release-root.sh" "${work}/good-tool"
  cp "${work}/canary.sh" "${new_dir}/release-root.sh"
  rotation_refused modified-new-checker "${R}" "${C}" FIXTURE_LIBRA_FAILURE=status-clean
  cp "${work}/good-tool" "${new_dir}/release-root.sh"
  chmod 0644 "${old_dir}/check-ci-green.sh"
  rotation_refused non-executable-ci "${R}" "${C}" FIXTURE_LIBRA_FAILURE=status-clean
  chmod 0755 "${old_dir}/check-ci-green.sh"

  # Failed and timed-out Libra queries refuse before any GitHub call.
  for query in status symbolic-ref rev-parse ls-tree cat-file; do
    rotation_refused "libra-${query}" "${R}" "${C}" "FIXTURE_LIBRA_FAILURE=${query}"
    rotation_refused "libra-${query}-slow" "${R}" "${C}" "FIXTURE_LIBRA_FAILURE=${query}-slow"
    grep -Fxq -- "30s|libra|${query}" "${work}/timeout-calls" || rotation_failed "libra-${query}-slow: bounded"
  done

  # Failures before the write leave the registered value untouched.
  rotation_case ci-failed 2 "${R}" "${C}" FIXTURE_CI=fail
  rotation_gh ci-failed "${api}"
  rotation_unwritten ci-failed "${old_sha}"
  rotation_case ci-running 2 "${R}" "${C}" FIXTURE_CI=running
  rotation_gh ci-running "${api}"
  rotation_unwritten ci-running "${old_sha}"
  rotation_case ci-slow 2 "${R}" "${C}" FIXTURE_CI=slow FIXTURE_SHORT=ci
  rotation_gh ci-slow "${api}"
  rotation_unwritten ci-slow "${old_sha}"
  rotation_case deadline-before-ci 2 "${work}/scripts/rotate-deadline0.sh" "${C}"
  rotation_gh deadline-before-ci
  rotation_unwritten deadline-before-ci "${old_sha}"
  # SECONDS has whole-second steps, so each late reply exceeds the deadline by two seconds.
  rotation_case deadline-after-ci 2 "${work}/scripts/rotate-deadline3.sh" "${C}" FIXTURE_CI=late
  rotation_gh deadline-after-ci "${api}"
  rotation_unwritten deadline-after-ci "${old_sha}"
  rotation_case deadline-before-write 2 "${work}/scripts/rotate-deadline3.sh" "${C}" FIXTURE_READ_PLAN=late
  rotation_gh deadline-before-write "${api}" "${get}"
  rotation_unwritten deadline-before-write "${old_sha}"
  rotation_case pre-read-failed 2 "${R}" "${C}" FIXTURE_READ_PLAN=fail
  rotation_gh pre-read-failed "${api}" "${get}"
  rotation_unwritten pre-read-failed "${old_sha}"
  rotation_case pre-read-slow 2 "${R}" "${C}" FIXTURE_READ_PLAN=slow FIXTURE_SHORT=gh
  rotation_gh pre-read-slow "${api}" "${get}"
  rotation_unwritten pre-read-slow "${old_sha}"
  rotation_case pre-read-junk 2 "${R}" "${C}" FIXTURE_READ_PLAN=value:fixture-junk
  rotation_gh pre-read-junk "${api}" "${get}"
  rotation_unwritten pre-read-junk "${old_sha}"
  ! grep -Fq -- fixture-junk "${work}/err" || rotation_failed "pre-read-junk: value disclosed"
  rotation_set "${other_sha}"
  rotation_case not-source 2 "${R}" "${C}"
  rotation_gh not-source "${api}" "${get}"
  rotation_unwritten not-source "${other_sha}"
  rotation_stderr not-source "current pin ${other_sha} is not the rotation source"
  rotation_set "${old_sha}"
  rotation_case reverse-not-source 2 "${R}" "${C}" ORION_PIN_ROTATION_MODE=reverse -PIN_TOOL_ROOT
  rotation_gh reverse-not-source "${get}"
  rotation_unwritten reverse-not-source "${old_sha}"
  rotation_stderr reverse-not-source "current pin ${old_sha} is not the rotation source"

  # After a write attempt, failures are indeterminate and the resolution command decides.
  rotation_case write-failed 3 "${R}" "${C}" FIXTURE_WRITE=fail
  rotation_gh write-failed "${api}" "${get}" "${set_new}"
  rotation_state write-failed "${old_sha}"
  rotation_unsure write-failed "${new_sha}"
  rotation_case resolve-unapplied 5 "${S}" "${C}"
  rotation_gh resolve-unapplied "${get}" "${get}" "${get}"
  rotation_trace resolve-unapplied "${source_reads[@]}"
  rotation_bounded resolve-unapplied 0
  rotation_stdout resolve-unapplied "release pin resolved: target not observed after settle; current value is the source ${old_sha}"
  rotation_quiet resolve-unapplied
  rotation_case write-slow 3 "${R}" "${C}" FIXTURE_WRITE=slow FIXTURE_SHORT=gh
  rotation_gh write-slow "${api}" "${get}" "${set_new}"
  rotation_state write-slow "${old_sha}"
  rotation_unsure write-slow "${new_sha}"
  rotation_case write-applied-slow 3 "${R}" "${C}" FIXTURE_WRITE=applied-slow FIXTURE_SHORT=gh
  rotation_gh write-applied-slow "${api}" "${get}" "${set_new}"
  rotation_state write-applied-slow "${new_sha}"
  rotation_unsure write-applied-slow "${new_sha}"
  rotation_case resolve-applied 0 "${S}" "${C}"
  rotation_gh resolve-applied "${get}" "${get}" "${get}" "${get}"
  rotation_trace resolve-applied "${source_reads[@]}" "${new_verify[@]}"
  rotation_bounded resolve-applied 2
  rotation_stdout resolve-applied "release pin resolved: target ${new_sha} registered and verified"
  rotation_quiet resolve-applied
  rotation_set "${old_sha}"
  rotation_case write-applied-failed 3 "${R}" "${C}" FIXTURE_WRITE=applied-fail
  rotation_gh write-applied-failed "${api}" "${get}" "${set_new}"
  rotation_state write-applied-failed "${new_sha}"
  rotation_unsure write-applied-failed "${new_sha}"
  rotation_set "${old_sha}"
  rotation_case read-back-failed 3 "${R}" "${C}" FIXTURE_READ_PLAN=ok,fail
  rotation_gh read-back-failed "${api}" "${get}" "${set_new}" "${get}"
  rotation_state read-back-failed "${new_sha}"
  rotation_unsure read-back-failed "${new_sha}"
  rotation_set "${old_sha}"
  rotation_case read-back-slow 3 "${R}" "${C}" FIXTURE_READ_PLAN=ok,slow FIXTURE_SHORT=gh
  rotation_gh read-back-slow "${api}" "${get}" "${set_new}" "${get}"
  rotation_unsure read-back-slow "${new_sha}"
  rotation_set "${old_sha}"
  rotation_case read-back-other 3 "${R}" "${C}" "FIXTURE_READ_PLAN=ok,value:${other_sha}"
  rotation_gh read-back-other "${api}" "${get}" "${set_new}" "${get}"
  rotation_unsure read-back-other "${new_sha}"
  rotation_set "${old_sha}"

  # A target that fails verification is rolled back by reverse rotation without the new root.
  rotation_case wrapper-failed 4 "${R}" "${C}" FIXTURE_AFTER_WRITE=dirty-new
  rotation_gh wrapper-failed "${api}" "${get}" "${set_new}" "${get}"
  rotation_trace wrapper-failed "${ci}" "${ci_read}" "${py_old}" "${old_read}" "${py_old}" "${old_variable}" "${py_old}" "${old_read}" "${py_old}" "${wrap_new}"
  rotation_state wrapper-failed "${new_sha}"
  rotation_stdout wrapper-failed "release pin write attempted: ${new_sha}"
  rotation_stderr wrapper-failed "release pin registered as ${new_sha} but wrapper verification failed; no release"
  rotation_refused resolve-dirty-new "${S}" "${C}"
  # The rollback keeps the forward environment, whose new root now fails every root check.
  mode="$(stat -c '%a' -- "${new_root}")"
  chmod 0770 "${new_root}"
  rotation_case rollback 0 "${R}" "${C}" ORION_PIN_ROTATION_MODE=reverse
  rotation_gh rollback "${get}" "${set_old}" "${get}" "${get}"
  rotation_trace rollback "${reverse_trace[@]}"
  rotation_bounded rollback 0
  rotation_old_only rollback
  rotation_state rollback "${old_sha}"
  rotation_stdout rollback "release pin write attempted: ${old_sha}" "release pin rotation complete: ${old_sha}"
  rotation_quiet rollback

  # The read-only resolution reports source, target, disagreement or verification failure.
  rotation_case resolve-reverse 0 "${S}" "${C}" ORION_PIN_ROTATION_MODE=reverse
  rotation_gh resolve-reverse "${get}" "${get}" "${get}" "${get}"
  rotation_trace resolve-reverse "${source_reads[@]}" "${old_verify[@]}"
  rotation_bounded resolve-reverse 0
  rotation_old_only resolve-reverse
  rotation_stdout resolve-reverse "release pin resolved: target ${old_sha} registered and verified"
  rotation_quiet resolve-reverse
  chmod "${mode}" "${new_root}"
  rm -f -- "${new_root}/untracked"
  rotation_case resolve-source 5 "${S}" "${C}"
  rotation_gh resolve-source "${get}" "${get}" "${get}"
  rotation_stdout resolve-source "release pin resolved: target not observed after settle; current value is the source ${old_sha}"
  rotation_case resolve-cleanup-failed 5 "${S}" "${C}" FIXTURE_RM=fail
  rotation_cleanup_failed resolve-cleanup-failed
  rotation_trace resolve-cleanup-failed "${source_reads[@]}"
  rotation_stdout resolve-cleanup-failed "release pin resolved: target not observed after settle; current value is the source ${old_sha}"
  rotation_quiet resolve-cleanup-failed
  rotation_set "${new_sha}"
  rotation_case resolve-reverse-source 5 "${S}" "${C}" ORION_PIN_ROTATION_MODE=reverse -PIN_TOOL_ROOT
  rotation_gh resolve-reverse-source "${get}" "${get}" "${get}"
  rotation_stdout resolve-reverse-source "release pin resolved: target not observed after settle; current value is the source ${new_sha}"
  rotation_set "${old_sha}"
  rotation_case resolve-disagree 3 "${S}" "${C}" "FIXTURE_READ_PLAN=ok,ok,value:${new_sha}"
  rotation_gh resolve-disagree "${get}" "${get}" "${get}"
  rotation_unresolved resolve-disagree
  rotation_case resolve-read-failed 3 "${S}" "${C}" FIXTURE_READ_PLAN=ok,fail
  rotation_gh resolve-read-failed "${get}" "${get}"
  rotation_unresolved resolve-read-failed
  rotation_case resolve-read-slow 3 "${S}" "${C}" FIXTURE_READ_PLAN=ok,ok,slow FIXTURE_SHORT=gh
  rotation_gh resolve-read-slow "${get}" "${get}" "${get}"
  rotation_unresolved resolve-read-slow
  rotation_case resolve-junk 3 "${S}" "${C}" FIXTURE_READ_PLAN=value:fixture-junk,value:fixture-junk,value:fixture-junk
  rotation_gh resolve-junk "${get}" "${get}" "${get}"
  rotation_unresolved resolve-junk
  ! grep -Fq -- fixture-junk "${work}/err" || rotation_failed "resolve-junk: value disclosed"
  rotation_set "${new_sha}"
  rotation_case resolve-unverified 4 "${S}" "${C}" "FIXTURE_READ_PLAN=ok,ok,ok,value:${other_sha}"
  rotation_gh resolve-unverified "${get}" "${get}" "${get}" "${get}"
  rotation_trace resolve-unverified "${source_reads[@]}" "${new_verify[@]}"
  rotation_stdout resolve-unverified
  rotation_stderr resolve-unverified "release pin target ${new_sha} observed but wrapper verification failed; no release"
  rotation_set "${other_sha}"
  rotation_case resolve-neither 3 "${S}" "${C}"
  rotation_gh resolve-neither "${get}" "${get}" "${get}"
  rotation_unresolved resolve-neither
  rotation_stderr resolve-neither "release pin observed ${other_sha}, neither source nor target"
  rotation_set "${old_sha}"
  rotation_refused resolve-variable-fd "${S}" "${C}" "ORION_RELEASE_VARIABLE_TOKEN_FD=${vfd}"
  rotation_refused resolve-missing-read-fd "${S}" "${C}" -ORION_RELEASE_READ_TOKEN_FD
  rotation_refused resolve-bash-env "${S}" "${C}" "BASH_ENV=${work}/empty-env"
  rotation_refused resolve-imported-function "${S}" "${C}" 'BASH_FUNC_timeout%%=() { : > "${FIXTURE_CANARY}"; }'
  cp "${old_dir}/gh-as.sh" "${work}/good-tool"
  cp "${work}/canary.sh" "${old_dir}/gh-as.sh"
  rotation_refused resolve-modified-old-gh-as "${S}" "${C}" FIXTURE_LIBRA_FAILURE=status-clean
  cp "${work}/good-tool" "${old_dir}/gh-as.sh"

  exec {rfd}<&- {vfd}<&-
  printf 'legacy rotation fixtures ok: %d\n' "${count}"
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
  --legacy-rotation-fixtures)
    (( $# == 2 )) || fail
    legacy_rotation_fixtures "$2"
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
