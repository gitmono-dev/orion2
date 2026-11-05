#!/bin/sh
set -eu
umask 077

RC="${ORION_STORAGE_RC:-/usr/bin/rc}"
ENDPOINT="${ORION_STORAGE_ENDPOINT:-http://rustfs:9000}"
BUCKET="${ORION_STORAGE_BUCKET:?ORION_STORAGE_BUCKET is required}"
POLICY_NAME="${ORION_STORAGE_POLICY_NAME:-orion2-server}"

fail() {
  printf '%s\n' "$1" >&2
  exit 1
}

[ -z "${ORION_STORAGE_ADMIN_ACCESS_KEY:-}" ] || \
  fail "ORION_STORAGE_ADMIN_ACCESS_KEY is forbidden; use *_FILE"
[ -z "${ORION_STORAGE_ADMIN_SECRET_KEY:-}" ] || \
  fail "ORION_STORAGE_ADMIN_SECRET_KEY is forbidden; use *_FILE"
[ -z "${ORION_STORAGE_SERVER_ACCESS_KEY:-}" ] || \
  fail "ORION_STORAGE_SERVER_ACCESS_KEY is forbidden; use *_FILE"
[ -z "${ORION_STORAGE_SERVER_SECRET_KEY:-}" ] || \
  fail "ORION_STORAGE_SERVER_SECRET_KEY is forbidden; use *_FILE"

[ -x "${RC}" ] || fail "ORION_STORAGE_RC must be an executable pinned client"
command -v jq >/dev/null 2>&1 || fail "jq is required"
command -v timeout >/dev/null 2>&1 || fail "timeout is required"
command -v grep >/dev/null 2>&1 || fail "grep is required"
printf '%s\n' "${ENDPOINT}" | grep -Eq '^https?://[A-Za-z0-9.-]+(:[0-9]+)?$' || \
  fail "ORION_STORAGE_ENDPOINT must be an HTTP(S) origin without credentials or a path"
[ "${#BUCKET}" -ge 3 ] && [ "${#BUCKET}" -le 63 ] || fail "bucket name length must be 3..63"
case "${BUCKET}" in
  [a-z0-9]*[a-z0-9]) ;;
  *) fail "bucket name is illegal" ;;
esac
case "${BUCKET}" in
  *[!a-z0-9.-]*) fail "bucket name is illegal" ;;
esac
case "${POLICY_NAME}" in
  [A-Za-z0-9]*) ;;
  *) fail "policy name is illegal" ;;
esac
case "${POLICY_NAME}" in
  *[!A-Za-z0-9_-]*) fail "policy name is illegal" ;;
esac
[ "${#POLICY_NAME}" -le 128 ] || fail "policy name is illegal"

read_secret() {
  _name="$1"
  _path="$2"
  [ -n "${_path}" ] && [ -f "${_path}" ] || fail "${_name} must name a readable secret file"
  _value="$(cat -- "${_path}")"
  [ -n "${_value}" ] || fail "${_name} contains an empty secret"
  printf '%s' "${_value}"
}

ADMIN_ACCESS_KEY="$(read_secret ORION_STORAGE_ADMIN_ACCESS_KEY_FILE "${ORION_STORAGE_ADMIN_ACCESS_KEY_FILE:-}")"
ADMIN_SECRET_KEY="$(read_secret ORION_STORAGE_ADMIN_SECRET_KEY_FILE "${ORION_STORAGE_ADMIN_SECRET_KEY_FILE:-}")"
SERVER_ACCESS_KEY="$(read_secret ORION_STORAGE_SERVER_ACCESS_KEY_FILE "${ORION_STORAGE_SERVER_ACCESS_KEY_FILE:-}")"
SERVER_SECRET_KEY="$(read_secret ORION_STORAGE_SERVER_SECRET_KEY_FILE "${ORION_STORAGE_SERVER_SECRET_KEY_FILE:-}")"

validate_access_key() {
  case "$1" in
    *[!A-Za-z0-9._-]*) fail "$2 is illegal" ;;
  esac
  [ "${#1}" -ge 3 ] && [ "${#1}" -le 128 ] || fail "$2 is illegal"
}
validate_access_key "${ADMIN_ACCESS_KEY}" "admin access key"
validate_access_key "${SERVER_ACCESS_KEY}" "server access key"
[ "${#ADMIN_SECRET_KEY}" -ge 8 ] && [ "${#SERVER_SECRET_KEY}" -ge 8 ] || \
  fail "storage secret keys must contain at least 8 bytes"
[ "${SERVER_ACCESS_KEY}" != "${ADMIN_ACCESS_KEY}" ] || \
  fail "server must not reuse the admin identity"
[ "${SERVER_SECRET_KEY}" != "${ADMIN_SECRET_KEY}" ] || \
  fail "server must not reuse the admin secret"

WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/orion2-storage.XXXXXXXX")"
trap 'rm -rf -- "${WORK_DIR}"' EXIT
HOME="${WORK_DIR}/home"
export HOME
mkdir -p "${HOME}"
POLICY_FILE="${WORK_DIR}/policy.json"
SENTINEL_FILE="${WORK_DIR}/sentinel"

jq -n --arg bucket "${BUCKET}" '{
  Version: "2012-10-17",
  Statement: [
    {
      Sid: "Orion2ObjectAccess",
      Effect: "Allow",
      Action: ["s3:GetObject", "s3:PutObject", "s3:DeleteObject"],
      Resource: [
        ("arn:aws:s3:::" + $bucket + "/environment/*"),
        ("arn:aws:s3:::" + $bucket + "/.preflight/*"),
        ("arn:aws:s3:::" + $bucket + "/.readiness/sentinel")
      ]
    },
    {
      Sid: "Orion2ScopedList",
      Effect: "Allow",
      Action: ["s3:ListBucket"],
      Resource: ("arn:aws:s3:::" + $bucket),
      Condition: {
        StringLike: {
          "s3:prefix": ["environment/*", ".preflight/*", ".readiness/sentinel"]
        }
      }
    }
  ]
}' > "${POLICY_FILE}"
printf 'orion2 readiness\n' > "${SENTINEL_FILE}"
jq -n '{
  Rules: [{
    ID: "orion2-preflight-expiry",
    Status: "Enabled",
    Filter: {Prefix: ".preflight/"},
    Expiration: {Days: 1}
  }]
}' > "${WORK_DIR}/lifecycle.json"

rc_call() {
  timeout 30 "${RC}" --quiet "$@" >/dev/null
}

rc_call alias set orion2-bootstrap "${ENDPOINT}" "${ADMIN_ACCESS_KEY}" "${ADMIN_SECRET_KEY}"
rc_call mb --ignore-existing "orion2-bootstrap/${BUCKET}"
rc_call anonymous set private "orion2-bootstrap/${BUCKET}"
rc_call admin policy create orion2-bootstrap "${POLICY_NAME}" "${POLICY_FILE}"
rc_call admin user add orion2-bootstrap "${SERVER_ACCESS_KEY}" "${SERVER_SECRET_KEY}"
rc_call admin policy attach orion2-bootstrap "${POLICY_NAME}" --user "${SERVER_ACCESS_KEY}"
rc_call bucket lifecycle rule import "orion2-bootstrap/${BUCKET}" "${WORK_DIR}/lifecycle.json"
rc_call object copy "${SENTINEL_FILE}" "orion2-bootstrap/${BUCKET}/.readiness/sentinel"

printf 'storage bootstrap complete: bucket=%s policy=%s\n' "${BUCKET}" "${POLICY_NAME}"
