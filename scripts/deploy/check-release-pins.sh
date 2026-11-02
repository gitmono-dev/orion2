#!/usr/bin/env bash
set -euo pipefail
umask 077

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
SHA_PATTERN='^[0-9a-f]{40}$'

fail() {
  printf 'release pin check rejected\n' >&2
  exit 2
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
  local root="$1" expected_sha="$2" actual_sha
  validate_sha "${expected_sha}"
  [[ "${root}" == /* && -d "${root}" && ! -L "${root}" ]] || fail
  [[ -z "$(cd "${root}" && libra status --short)" ]] || fail
  ! (cd "${root}" && libra symbolic-ref HEAD >/dev/null 2>&1) || fail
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

MODE="${1:-}"
case "${MODE}" in
  --offline-fixtures)
    (( $# == 1 )) || fail
    offline_fixtures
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
