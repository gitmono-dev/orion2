#!/usr/bin/env bash
set -euo pipefail

export PYTHONDONTWRITEBYTECODE=1

SCRIPT_PATH="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)/$(basename -- "${BASH_SOURCE[0]}")"
SCRIPT_DIR="$(dirname -- "${SCRIPT_PATH}")"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"
COMPOSE_FILE="${REPO_ROOT}/deploy/compose.fullstack-debug.yaml"
CLEANUP_HELPER_IMAGE="postgres:15-alpine@sha256:fe0737ba566a2c5b2a28f34433c0a423261900ec17b9bf7ad115e1aae7e57f1b"

usage() {
  cat >&2 <<'EOF'
Usage:
  RUN_ID=<id> bash scripts/deploy/cl-e2e-smoke.sh
  bash scripts/deploy/cl-e2e-smoke.sh --self-test

Options:
  --self-test   Run offline RUN_ID boundary and script syntax self-tests without Docker.
  -h, --help    Show this help message.
EOF
}

validate_run_id() {
  local candidate="${1:-}"
  if [[ -z "${candidate}" ]]; then
    return 1
  fi
  if [[ ! "${candidate}" =~ ^[a-z0-9][a-z0-9-]{0,48}$ ]]; then
    return 1
  fi
  return 0
}

run_self_test() {
  bash -n "${SCRIPT_PATH}"

  local valid_cases=(
    "a"
    "clb36-e2e-010203"
    "0-test-run-id"
    "a123456789012345678901234567890123456789012345678"
  )
  local invalid_cases=(
    ""
    "-leading-dash"
    "UpperCase"
    "under_score"
    "../escape"
    "has space"
    "dot.not.allowed"
    "a1234567890123456789012345678901234567890123456789"
  )

  local c
  for c in "${valid_cases[@]}"; do
    if ! validate_run_id "${c}"; then
      echo "ERROR: --self-test expected valid RUN_ID '${c}' to pass" >&2
      exit 1
    fi
  done

  for c in "${invalid_cases[@]}"; do
    if validate_run_id "${c}"; then
      echo "ERROR: --self-test expected invalid RUN_ID '${c}' to fail" >&2
      exit 1
    fi
  done

  if [[ ! -f "${COMPOSE_FILE}" ]]; then
    echo "ERROR: --self-test missing compose file: ${COMPOSE_FILE}" >&2
    exit 1
  fi

  echo "OK: cl-e2e-smoke.sh --self-test passed (${#valid_cases[@]} valid, ${#invalid_cases[@]} invalid RUN_ID cases)"
}

if [[ $# -gt 1 ]]; then
  usage
  exit 2
fi

if [[ $# -eq 1 ]]; then
  case "$1" in
    --self-test)
      run_self_test
      exit 0
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "ERROR: unknown argument '$1'" >&2
      usage
      exit 2
      ;;
  esac
fi

if ! validate_run_id "${RUN_ID:-}"; then
  echo "ERROR: RUN_ID is required and must match ^[a-z0-9][a-z0-9-]{0,48}\$ (got '${RUN_ID:-}')" >&2
  exit 1
fi

PROJECT_NAME="orion2-${RUN_ID}"
STATE_DIR="${REPO_ROOT}/.tmp/test-infra/cl-e2e-smoke/${RUN_ID}"
SECRET_DIR="${STATE_DIR}/secrets"
RUNTIME_ENV="${STATE_DIR}/runtime.env"
STORE_DIR="${STATE_DIR}/scorpio-store"
LOCK_NET="${PROJECT_NAME}__cl_e2e_lock"

OWNED_LOCK_NET=0
OWNED_STATE_DIR=0
OWNED_STACK=0
IN_ACQUIRE=0
DEFER_SIGNAL=""
SIGNAL_RC=0
CLEANUP_DONE=0

check_deps() {
  if ! command -v docker >/dev/null 2>&1; then
    echo "BLOCKED: DEP-02 (docker CLI not found)" >&2
    exit 2
  fi
  if ! docker info >/dev/null 2>&1; then
    echo "BLOCKED: DEP-02 (docker daemon is not reachable)" >&2
    exit 2
  fi
  if ! docker compose version >/dev/null 2>&1; then
    echo "BLOCKED: DEP-02 (docker compose v2 plugin not available)" >&2
    exit 2
  fi
  local cmd
  for cmd in python3 findmnt realpath git curl libra; do
    if ! command -v "${cmd}" >/dev/null 2>&1; then
      echo "BLOCKED: DEP-CLB-03 (required host tool missing: ${cmd})" >&2
      exit 2
    fi
  done
  if [[ ! -c /dev/fuse || ! -r /dev/fuse || ! -w /dev/fuse ]]; then
    echo "BLOCKED: DEP-CLB-03 (/dev/fuse is not available/readable/writable)" >&2
    exit 2
  fi
  local required_files=(
    "${REPO_ROOT}/../scorpiofs/Dockerfile"
    "${REPO_ROOT}/../libra/Cargo.toml"
    "${REPO_ROOT}/../mega2/Dockerfile"
    "${REPO_ROOT}/../megaui/apps/web/Dockerfile"
    "${REPO_ROOT}/../megaui/apps/collab-server/Dockerfile"
  )
  local req_file
  for req_file in "${required_files[@]}"; do
    if [[ ! -f "${req_file}" ]]; then
      echo "BLOCKED: DEP-CLB-03 (missing sibling file: ${req_file})" >&2
      exit 2
    fi
  done

  local check_parent="${STORE_DIR}"
  while [[ ! -e "${check_parent}" ]]; do
    local next_parent
    next_parent="$(dirname -- "${check_parent}")"
    if [[ "${next_parent}" == "${check_parent}" ]]; then
      break
    fi
    check_parent="${next_parent}"
  done
  local canon_store
  canon_store="$(realpath -m -- "${STORE_DIR}")"
  if [[ "${canon_store}" == "/var/lib/docker/volumes" || "${canon_store}" == /var/lib/docker/volumes/* ]]; then
    echo "BLOCKED: DEP-CLB-03 (store dir must not reside under /var/lib/docker/volumes)" >&2
    exit 2
  fi
  local propagation
  propagation="$(findmnt -no PROPAGATION -T "${check_parent}" 2>/dev/null || true)"
  if [[ ! ",${propagation}," =~ (^|[,[:space:]])shared([,[:space:]]|$) ]]; then
    echo "BLOCKED: DEP-CLB-03 (parent mount does not have shared propagation; got '${propagation}')" >&2
    exit 2
  fi
}

run_compose() {
  local env_file="$1"
  shift
  local -a env_args=("PATH=${PATH}" "HOME=${HOME:-/root}")
  local var
  for var in DOCKER_HOST DOCKER_CONFIG DOCKER_CONTEXT DOCKER_TLS_VERIFY DOCKER_CERT_PATH XDG_RUNTIME_DIR; do
    if [[ -n "${!var:-}" ]]; then
      env_args+=("${var}=${!var}")
    fi
  done
  env -i "${env_args[@]}" docker compose -p "${PROJECT_NAME}" --env-file "${env_file}" -f "${COMPOSE_FILE}" "$@"
}

run_compose_timeout() {
  local timeout_secs="$1"
  shift
  local env_file="$1"
  shift
  local -a env_args=("PATH=${PATH}" "HOME=${HOME:-/root}")
  local var
  for var in DOCKER_HOST DOCKER_CONFIG DOCKER_CONTEXT DOCKER_TLS_VERIFY DOCKER_CERT_PATH XDG_RUNTIME_DIR; do
    if [[ -n "${!var:-}" ]]; then
      env_args+=("${var}=${!var}")
    fi
  done
  timeout --kill-after=15 "${timeout_secs}" \
    env -i "${env_args[@]}" docker compose -p "${PROJECT_NAME}" --env-file "${env_file}" -f "${COMPOSE_FILE}" "$@"
}

redact_stream() {
  python3 -c '
import re, sys
from pathlib import Path
secret_dir = Path(sys.argv[1])
runtime_env = Path(sys.argv[2])
secrets = []
if secret_dir.is_dir():
    for entry in secret_dir.iterdir():
        if entry.is_file():
            try:
                val = entry.read_text(encoding="utf-8", errors="ignore").strip()
                if len(val) >= 6:
                    secrets.append(val)
            except OSError:
                pass
if runtime_env.is_file():
    try:
        for line in runtime_env.read_text(encoding="utf-8", errors="ignore").splitlines():
            if "=" in line:
                k, v = line.split("=", 1)
                if any(tok in k.upper() for tok in ("SECRET", "PASSWORD", "TOKEN", "KEY", "COOKIE")) and len(v) >= 6:
                    secrets.append(v)
    except OSError:
        pass
secrets = sorted(set(secrets), key=len, reverse=True)
data = sys.stdin.read()
for s in secrets:
    data = data.replace(s, "***REDACTED***")
data = re.sub(r"(https?://)[^/\s@]+@", r"\1***REDACTED***@", data)
data = re.sub(r"(?i)(authorization:\s*(?:bearer|basic)\s+)[^\s\"'\'']+", r"\1***REDACTED***", data)
data = re.sub(r"(better-auth\.session_token=)[^;\s\"'\'']+", r"\1***REDACTED***", data)
sys.stdout.write(data)
' "${SECRET_DIR}" "${RUNTIME_ENV}"
}

remove_dir_root_safe() {
  local target_dir="$1"
  if [[ -z "${target_dir}" || ! -e "${target_dir}" ]]; then
    return 0
  fi
  rm -rf -- "${target_dir}" 2>/dev/null || true
  if [[ -e "${target_dir}" ]]; then
    local canon_target=""
    canon_target="$(realpath -- "${target_dir}" 2>/dev/null || true)"
    if [[ -n "${canon_target}" && "${canon_target}" != "/" ]]; then
      timeout --kill-after=10 60 docker run --rm --network none --user 0:0 \
        -v "${canon_target}:/cleanup-target" \
        --entrypoint /bin/sh \
        "${CLEANUP_HELPER_IMAGE}" \
        -c 'rm -rf /cleanup-target/* /cleanup-target/.[!.]* /cleanup-target/..?*' >/dev/null 2>&1 || true
    fi
    rm -rf -- "${target_dir}" || true
  fi
  [[ ! -e "${target_dir}" ]]
}

on_signal() {
  local sig="$1"
  if [[ "${IN_ACQUIRE}" -eq 1 ]]; then
    DEFER_SIGNAL="${sig}"
    return
  fi
  case "${sig}" in
    INT)  SIGNAL_RC=130 ;;
    TERM) SIGNAL_RC=143 ;;
    *)    SIGNAL_RC=1 ;;
  esac
  exit "${SIGNAL_RC}"
}

check_deferred_signal() {
  if [[ -n "${DEFER_SIGNAL}" ]]; then
    local sig="${DEFER_SIGNAL}"
    DEFER_SIGNAL=""
    on_signal "${sig}"
  fi
}

cleanup() {
  local orig_rc=$?
  if [[ "${CLEANUP_DONE}" -eq 1 ]]; then
    return
  fi
  CLEANUP_DONE=1
  trap - EXIT INT TERM
  set +e

  if [[ "${SIGNAL_RC}" -ne 0 ]]; then
    orig_rc="${SIGNAL_RC}"
  fi

  local cleanup_rc=0
  if [[ "${OWNED_STACK}" -eq 1 ]]; then
    local env_for_down="${RUNTIME_ENV}"
    local tmp_down_env=""
    if [[ ! -f "${env_for_down}" ]]; then
      tmp_down_env="$(mktemp)"
      chmod 600 "${tmp_down_env}"
      cat >"${tmp_down_env}" <<'EOF'
ORION_SECRET_DIR=/tmp/cl-e2e-down-secrets
SCORPIO_HOST_STORE_DIR=/tmp/cl-e2e-down-store
MEGA2_PG_PASSWORD=placeholder-down
MEGA2_S3_ACCESS_KEY=placeholder-down
MEGA2_S3_SECRET_KEY=placeholder-down
MEGAUI_AUTH_SECRET=placeholder-down-32bytes-minimum
MEGAUI_COLLAB_TOKEN=placeholder-down
MEGAUI_MAIL_BEARER=placeholder-down
ORION_PG_PASSWORD=placeholder-down
ORION_S3_ACCESS_KEY=placeholder-down
ORION_S3_SECRET_KEY=placeholder-down
EOF
      env_for_down="${tmp_down_env}"
    fi

    if [[ "${orig_rc}" -ne 0 ]]; then
      echo "[cl-e2e] failure detected (rc=${orig_rc}); capturing redacted tail of service logs before teardown" >&2
      for svc in megaui-db-init mega2 orion-server orion-worker megaui buck2; do
        echo "--- ${svc} logs (redacted tail 40) ---" >&2
        run_compose_timeout 30 "${env_for_down}" logs --no-color --tail=40 "${svc}" 2>&1 | redact_stream >&2 || true
      done
    fi

    run_compose_timeout 120 "${env_for_down}" down -v --remove-orphans >/dev/null 2>&1 || cleanup_rc=1
    if [[ -n "${tmp_down_env}" ]]; then
      rm -f -- "${tmp_down_env}" || true
    fi

    local rem_c rem_v rem_n
    rem_c="$(docker ps -aq --filter "label=com.docker.compose.project=${PROJECT_NAME}")"
    rem_v="$(docker volume ls -q --filter "label=com.docker.compose.project=${PROJECT_NAME}")"
    rem_n="$(docker network ls -q --filter "label=com.docker.compose.project=${PROJECT_NAME}")"
    if [[ -n "${rem_c}" || -n "${rem_v}" || -n "${rem_n}" ]]; then
      echo "ERROR: residual Docker resources remain for ${PROJECT_NAME}: containers='${rem_c}' volumes='${rem_v}' networks='${rem_n}'" >&2
      cleanup_rc=1
    fi
  fi

  if [[ "${OWNED_STATE_DIR}" -eq 1 ]]; then
    if ! remove_dir_root_safe "${STORE_DIR}"; then
      echo "ERROR: failed to remove store directory '${STORE_DIR}'" >&2
      cleanup_rc=1
    fi
    if ! remove_dir_root_safe "${STATE_DIR}"; then
      echo "ERROR: failed to remove state directory '${STATE_DIR}'" >&2
      cleanup_rc=1
    fi
    if [[ -e "${STATE_DIR}" || -e "${STORE_DIR}" ]]; then
      echo "ERROR: residual state/store directory remains after cleanup" >&2
      cleanup_rc=1
    fi
  fi

  if [[ "${OWNED_LOCK_NET}" -eq 1 ]]; then
    docker network rm "${LOCK_NET}" >/dev/null 2>&1 || cleanup_rc=1
  fi

  if [[ "${orig_rc}" -eq 0 && "${cleanup_rc}" -ne 0 ]]; then
    exit "${cleanup_rc}"
  fi
  if [[ "${orig_rc}" -eq 0 ]]; then
    echo "OK: cl-e2e-smoke teardown complete with zero residual (project=${PROJECT_NAME})"
  fi
  exit "${orig_rc}"
}

pick_free_port() {
  python3 - <<'PY'
import socket
s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
s.bind(("127.0.0.1", 0))
print(s.getsockname()[1])
s.close()
PY
}

check_deps

trap 'on_signal INT' INT
trap 'on_signal TERM' TERM
trap cleanup EXIT

IN_ACQUIRE=1
if docker network create --driver bridge --internal "${LOCK_NET}" >/dev/null 2>&1; then
  OWNED_LOCK_NET=1
  IN_ACQUIRE=0
  check_deferred_signal
else
  IN_ACQUIRE=0
  check_deferred_signal
  echo "ERROR: RUN_ID '${RUN_ID}' lock '${LOCK_NET}' already exists" >&2
  exit 1
fi

existing_c="$(docker ps -aq --filter "label=com.docker.compose.project=${PROJECT_NAME}")"
existing_v="$(docker volume ls -q --filter "label=com.docker.compose.project=${PROJECT_NAME}")"
existing_n="$(docker network ls -q --filter "label=com.docker.compose.project=${PROJECT_NAME}")"
if [[ -n "${existing_c}" || -n "${existing_v}" || -n "${existing_n}" || -e "${STATE_DIR}" ]]; then
  echo "ERROR: RUN_ID '${RUN_ID}' already has existing Docker resources or state directory" >&2
  exit 1
fi

OWNED_STATE_DIR=1
mkdir -p -- "$(dirname -- "${STATE_DIR}")"
(umask 077 && mkdir -m 0700 -- "${STATE_DIR}")
(umask 077 && mkdir -m 0700 -- "${SECRET_DIR}")
mkdir -m 0755 -- "${STORE_DIR}"
chmod 700 "${STATE_DIR}" "${SECRET_DIR}"
chmod 755 "${STORE_DIR}"

OWNED_STACK=1

CANON_STORE_DIR="$(realpath -- "${STORE_DIR}")"
CANON_SECRET_DIR="$(realpath -- "${SECRET_DIR}")"

MEGAUI_PORT="${MEGAUI_HOST_PORT:-$(pick_free_port)}"
COLLAB_PORT="${MEGAUI_COLLAB_HOST_PORT:-$(pick_free_port)}"
ORION_PORT="${ORION_SERVER_HOST_PORT:-$(pick_free_port)}"
MEGA2_PORT="${MEGA2_HOST_PORT:-$(pick_free_port)}"
SCORPIO_PORT="${SCORPIO_HOST_PORT:-$(pick_free_port)}"

echo "[cl-e2e] generating dynamic secrets (project=${PROJECT_NAME})"
python3 - "${CANON_SECRET_DIR}" "${RUNTIME_ENV}" "${CANON_STORE_DIR}" "${RUN_ID}" \
  "${MEGAUI_PORT}" "${COLLAB_PORT}" "${ORION_PORT}" "${MEGA2_PORT}" "${SCORPIO_PORT}" <<'PY'
import base64
import os
import secrets
import sys
import uuid
from pathlib import Path

secret_dir = Path(sys.argv[1]).resolve()
runtime_env = Path(sys.argv[2])
store_dir = Path(sys.argv[3]).resolve()
run_id = sys.argv[4]
megaui_port, collab_port, orion_port, mega2_port, scorpio_port = sys.argv[5:10]

mega2_pg_pass = secrets.token_hex(24)
mega2_s3_ak = "m2ak" + secrets.token_hex(8)
mega2_s3_sk = secrets.token_hex(24)
megaui_auth_secret = secrets.token_hex(32)
megaui_collab_token = secrets.token_hex(24)
megaui_mail_bearer = secrets.token_hex(24)

orion_pg_pass = secrets.token_hex(24)
orion_s3_admin_ak = "oadm" + secrets.token_hex(8)
orion_s3_admin_sk = secrets.token_hex(24)
orion_s3_srv_ak = "osrv" + secrets.token_hex(8)
orion_s3_srv_sk = secrets.token_hex(24)
orion_jwt_secret = secrets.token_hex(32)

cl_webhook_secret = secrets.token_hex(32)
ci_callback_secret = secrets.token_hex(32)
webhook_enc_key = base64.b64encode(secrets.token_bytes(32)).decode("ascii")
dev_password = "DevPass!" + secrets.token_hex(12)
ro_password = "RoPass!" + secrets.token_hex(12)

def write_secret(path: Path, value: str) -> None:
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as f:
        f.write(value + "\n")
    os.chmod(path, 0o600)

write_secret(secret_dir / "orion_database_url", f"postgres://orion2:{orion_pg_pass}@orion-postgres:5432/orion2")
write_secret(secret_dir / "orion_jwt_hmac_secret", orion_jwt_secret)
write_secret(secret_dir / "orion_s3_admin_access_key", orion_s3_admin_ak)
write_secret(secret_dir / "orion_s3_admin_secret_key", orion_s3_admin_sk)
write_secret(secret_dir / "orion_s3_access_key_id", orion_s3_srv_ak)
write_secret(secret_dir / "orion_s3_secret_access_key", orion_s3_srv_sk)
write_secret(secret_dir / "orion_mega2_cl_webhook_secret", cl_webhook_secret)
write_secret(secret_dir / "orion_mega2_callback_secret", ci_callback_secret)
write_secret(secret_dir / "dev_password", dev_password)
write_secret(secret_dir / "ro_password", ro_password)

# Phase 0 env: review + cedar=enforce (ci_checks=false only while merging the initial /.mega_cedar.json reader policy)
env_lines = [
    f"ORION_SECRET_DIR={secret_dir}",
    f"SCORPIO_HOST_STORE_DIR={store_dir}",
    "MEGA2_PG_USER=mega2",
    "MEGA2_PG_DB=mega2",
    f"MEGA2_PG_PASSWORD={mega2_pg_pass}",
    "MEGA2_S3_BUCKET=mega2",
    f"MEGA2_S3_ACCESS_KEY={mega2_s3_ak}",
    f"MEGA2_S3_SECRET_KEY={mega2_s3_sk}",
    f"MEGA2_MST2_INSTANCE_UUID={uuid.uuid4()}",
    "MEGA2_CONFIG_FILE=/etc/mega2/config-review.toml",
    "MEGA2_ADMIN=clbdev",
    "MEGA2_PUSH_POLICY=review",
    "MEGA2_CEDAR_ENFORCEMENT=enforce",
    "MEGA2_GIT_ANONYMOUS_ACCESS=true",
    "MEGA2_GIT_PUSH_AUTH=",
    "MEGA2_OCI_ENABLED=false",
    "MEGA2_CI_CHECKS_ENABLED=false",
    f"MEGA2_CI_CHECKS_HMAC_SECRET={ci_callback_secret}",
    f"MEGA2_WEBHOOK_SECRET_ENC_KEY={webhook_enc_key}",
    "MEGA2_WEBHOOK_ALLOW_HTTP=true",
    "MEGA2_WEBHOOK_ALLOW_LOOPBACK=false",
    "MEGA2_WEBHOOK_ALLOWED_PRIVATE_CIDRS=",
    "MEGAUI_PG_DB=megaui",
    f"MEGAUI_AUTH_SECRET={megaui_auth_secret}",
    f"MEGAUI_COLLAB_TOKEN={megaui_collab_token}",
    f"MEGAUI_MAIL_BEARER={megaui_mail_bearer}",
    "ORION_PG_USER=orion2",
    "ORION_PG_DB=orion2",
    f"ORION_PG_PASSWORD={orion_pg_pass}",
    "ORION_S3_BUCKET=orion2",
    f"ORION_S3_ACCESS_KEY={orion_s3_admin_ak}",
    f"ORION_S3_SECRET_KEY={orion_s3_admin_sk}",
    f"ORION_LOCK_KEY=orion2-{run_id}",
    "ORION_JWT_ISSUER=https://orion2.internal/issuer",
    "ORION_JWT_AUDIENCE=orion.v1.server",
    "ORION_JWT_CURRENT_KEY_ID=orion2-current",
    "ORION_MEGA2_CL_WEBHOOK_SECRET_FILE=/run/secrets/orion_mega2_cl_webhook_secret",
    "ORION_MEGA2_CALLBACK_BASE_URL=http://mega2:8000",
    "ORION_MEGA2_CALLBACK_SECRET_FILE=/run/secrets/orion_mega2_callback_secret",
    f"ORION_MEGA2_DETAILS_URL_BASE=http://127.0.0.1:{megaui_port}/en/workspace/cls",
    "ORION_MEGA2_DEFAULT_ENV_ID=env-fullstack-1",
    "ORION_MEGA2_DEFAULT_TARGETS=//:",
    "ORION2_BASE_URL=http://orion-server:8080",
    f"ORION2_JWT_HMAC_SECRET={orion_jwt_secret}",
    "ORION2_JWT_ISSUER=https://orion2.internal/issuer",
    "ORION2_JWT_AUDIENCE=orion.v1.server",
    "ORION2_JWT_KEY_ID=orion2-current",
    "ORION2_ENVIRONMENT_ID=env-fullstack-1",
    "ORION2_DEFAULT_TARGETS=//:",
    f"ORION_WORKER_ID=worker-{run_id}",
    "ORION_WORKER_ENVIRONMENT_ID=env-fullstack-1",
    "ORION_WORKER_HOSTNAME=orion-worker",
    "ORION_WORKER_WORKSPACE_BACKEND=libra",
    f"MEGAUI_HOST_PORT={megaui_port}",
    f"MEGAUI_COLLAB_HOST_PORT={collab_port}",
    f"ORION_SERVER_HOST_PORT={orion_port}",
    f"MEGA2_HOST_PORT={mega2_port}",
    f"SCORPIO_HOST_PORT={scorpio_port}",
]

fd = os.open(runtime_env, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
with os.fdopen(fd, "w", encoding="utf-8") as f:
    f.write("\n".join(env_lines) + "\n")
os.chmod(runtime_env, 0o600)
PY

echo "[cl-e2e] Phase 0: starting mega2 + megaui in review+cedar-enforce to seed /.mega_cedar.json (clbdev=admin, clbreadonly=reader)"
run_compose_timeout 900 "${RUNTIME_ENV}" up -d --build --wait mega2-postgres mega2-redis mega2-rustfs-init mega2 megaui-db-init megaui-collab megaui

# Discover exact Docker bridge subnet for webhook private CIDR allowlist
BRIDGE_SUBNET="$(docker network inspect -f '{{(index .IPAM.Config 0).Subnet}}' "${PROJECT_NAME}_fullstack-debug-net")"
if [[ -z "${BRIDGE_SUBNET}" ]]; then
  echo "ERROR: failed to discover Docker bridge subnet for ${PROJECT_NAME}_fullstack-debug-net" >&2
  exit 1
fi
echo "[cl-e2e] discovered bridge subnet: ${BRIDGE_SUBNET}"

# Sign up clbdev + clbreadonly, generate PAT, and merge /.mega_cedar.json adding clbreadonly to UserGroup::"reader"
python3 - "${STATE_DIR}" "${CANON_SECRET_DIR}" "${RUN_ID}" \
  "http://127.0.0.1:${MEGA2_PORT}" \
  "http://127.0.0.1:${MEGAUI_PORT}" <<'PY'
import json
import os
import shutil
import subprocess
import sys
import urllib.error
import urllib.request
from pathlib import Path

state_dir = Path(sys.argv[1]).resolve()
secret_dir = Path(sys.argv[2]).resolve()
run_id = sys.argv[3]
mega2_base = sys.argv[4].rstrip("/")
megaui_base = sys.argv[5].rstrip("/")

dev_password = (secret_dir / "dev_password").read_text(encoding="utf-8").strip()
ro_password = (secret_dir / "ro_password").read_text(encoding="utf-8").strip()

class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None

opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())

def http_req(method: str, url: str, body=None, headers=None, timeout: int = 20):
    hdrs = {}
    if headers:
        hdrs.update(headers)
    data = None
    if body is not None:
        data = json.dumps(body).encode("utf-8")
        hdrs.setdefault("Content-Type", "application/json")
    req = urllib.request.Request(url, data=data, headers=hdrs, method=method)
    try:
        with opener.open(req, timeout=timeout) as resp:
            return resp.status, resp.headers, resp.read().decode("utf-8", errors="replace")
    except urllib.error.HTTPError as err:
        return err.code, err.headers, err.read().decode("utf-8", errors="replace")

def extract_cookie(headers, prefix: str = "better-auth.session_token=") -> str:
    for entry in (headers.get_all("Set-Cookie") or []):
        if entry.startswith(prefix):
            return entry.split(";", 1)[0]
    raise RuntimeError(f"missing session cookie {prefix!r}")

def sign_up(name: str, email: str, password: str) -> str:
    code, hdrs, raw = http_req(
        "POST",
        f"{megaui_base}/api/auth/sign-up/email",
        body={"name": name, "email": email, "password": password},
        headers={"Origin": megaui_base},
    )
    if code != 200:
        raise RuntimeError(f"sign-up failed for {name}: HTTP {code} {raw[:300]}")
    cookie = extract_cookie(hdrs)
    sc, _, sr = http_req("GET", f"{megaui_base}/api/auth/get-session", headers={"Cookie": cookie, "Origin": megaui_base})
    if sc != 200 or name not in sr:
        raise RuntimeError(f"get-session failed for {name}: HTTP {sc} {sr[:300]}")
    return cookie

dev_cookie = sign_up("clbdev", f"clbdev-{run_id}@clb36.local", dev_password)
ro_cookie = sign_up("clbreadonly", f"clbreadonly-{run_id}@clb36.local", ro_password)

code, _, raw = http_req("POST", f"{mega2_base}/api/v1/user/token/generate", headers={"Cookie": dev_cookie})
if code != 200:
    raise RuntimeError(f"mega2 token generate failed: HTTP {code} {raw[:300]}")
dev_pat = json.loads(raw).get("data")
if not dev_pat or not isinstance(dev_pat, str):
    raise RuntimeError(f"unexpected token generate response: {raw[:200]}")

def write_secret(path: Path, value: str) -> None:
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as f:
        f.write(value + "\n")
    os.chmod(path, 0o600)

write_secret(secret_dir / "dev_cookie", dev_cookie)
write_secret(secret_dir / "ro_cookie", ro_cookie)
write_secret(secret_dir / "dev_pat", dev_pat)

# Push /.mega_cedar.json update as a review CL and merge it while ci_checks=false.
# Pass credentials via a 0700 GIT_ASKPASS script (never embed PAT in URL or argv).
seed_dir = state_dir / "seed-cedar"
if seed_dir.exists():
    shutil.rmtree(seed_dir)
mega2_port = mega2_base.rsplit(":", 1)[1]
remote_root = f"http://127.0.0.1:{mega2_port}/"
askpass_path = secret_dir / "git_askpass.sh"
askpass_fd = os.open(askpass_path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o700)
with os.fdopen(askpass_fd, "w", encoding="utf-8") as f:
    f.write(
        "#!/bin/sh\n"
        'case "$1" in\n'
        '  *Username*) printf "%s\\n" "clbdev" ;;\n'
        '  *Password*) cat "$CL_E2E_PAT_FILE" ;;\n'
        "esac\n"
    )
os.chmod(askpass_path, 0o700)

env = os.environ.copy()
env["GIT_TERMINAL_PROMPT"] = "0"
env["GIT_ASKPASS"] = str(askpass_path)
env["CL_E2E_PAT_FILE"] = str(secret_dir / "dev_pat")

def run_git(args):
    proc = subprocess.run(["git", *args], env=env, capture_output=True, text=True, timeout=60)
    if proc.returncode != 0:
        err_out = (proc.stderr or proc.stdout or "").replace(dev_pat, "***REDACTED***")
        err_out = err_out.replace(dev_cookie, "***REDACTED***").replace(ro_cookie, "***REDACTED***")
        raise RuntimeError(f"git {args[0]} failed (rc={proc.returncode}): {err_out[-400:]}")
    return proc

run_git(["clone", "--quiet", remote_root, str(seed_dir)])

cedar_path = seed_dir / ".mega_cedar.json"
doc = json.loads(cedar_path.read_text(encoding="utf-8"))
users = doc.setdefault("users", {})
users['User::"clbdev"'] = {"euid": 'User::"clbdev"', "parents": ['UserGroup::"admin"']}
users['User::"clbreadonly"'] = {"euid": 'User::"clbreadonly"', "parents": ['UserGroup::"reader"']}
cedar_path.write_text(json.dumps(doc, indent=2) + "\n", encoding="utf-8")

run_git(["-C", str(seed_dir), "add", ".mega_cedar.json"])
run_git(
    ["-C", str(seed_dir), "-c", "user.name=clbdev", "-c", f"user.email=clbdev-{run_id}@clb36.local",
     "commit", "--quiet", "-m", "seed Cedar entities for clbdev (admin) and clbreadonly (reader)"]
)
run_git(["-C", str(seed_dir), "-c", "pack.window=0", "push", "--quiet", "origin", "HEAD:refs/heads/main"])
shutil.rmtree(seed_dir)

code, _, raw = http_req(
    "POST",
    f"{mega2_base}/api/v1/cl/list",
    body={"pagination": {"page": 1, "per_page": 20}, "additional": {"status": "open", "asc": False}},
    headers={"Cookie": dev_cookie},
)
if code != 200:
    raise RuntimeError(f"failed to list bootstrap CL: HTTP {code} {raw[:300]}")
items = (json.loads(raw).get("data") or {}).get("items") or []
if not items:
    raise RuntimeError("expected bootstrap Cedar CL after pushing /.mega_cedar.json")
boot_link = items[0]["link"]
code, _, raw = http_req("POST", f"{mega2_base}/api/v1/cl/{boot_link}/merge", headers={"Cookie": dev_cookie})
if code != 200:
    raise RuntimeError(f"failed to merge bootstrap Cedar CL {boot_link}: HTTP {code} {raw[:300]}")
print(f"[cl-e2e] Phase 0 PASS: merged /.mega_cedar.json bootstrap CL {boot_link} (clbdev=admin, clbreadonly=reader)")
PY

# Enable ci_checks=true + bridge CIDR allowlist on mega2 and start all 15 containers
python3 - "${RUNTIME_ENV}" "${BRIDGE_SUBNET}" <<'PY'
import os
import sys
from pathlib import Path

env_path = Path(sys.argv[1])
subnet = sys.argv[2]
updates = {
    "MEGA2_CI_CHECKS_ENABLED": "true",
    "MEGA2_WEBHOOK_ALLOW_HTTP": "true",
    "MEGA2_WEBHOOK_ALLOW_LOOPBACK": "false",
    "MEGA2_WEBHOOK_ALLOWED_PRIVATE_CIDRS": subnet,
}
out = []
for line in env_path.read_text(encoding="utf-8").splitlines():
    if "=" in line:
        k, _ = line.split("=", 1)
        if k in updates:
            out.append(f"{k}={updates[k]}")
            continue
    out.append(line)
fd = os.open(env_path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
with os.fdopen(fd, "w", encoding="utf-8") as f:
    f.write("\n".join(out) + "\n")
os.chmod(env_path, 0o600)
PY

echo "[cl-e2e] starting full 15-container stack (review + cedar=enforce + ci_checks=true + backend=libra)"
run_compose_timeout 900 "${RUNTIME_ENV}" up -d --build --wait --force-recreate mega2
run_compose_timeout 900 "${RUNTIME_ENV}" up -d --build --wait

echo "[cl-e2e] running Steps 1-5 end-to-end verification"
python3 - "${STATE_DIR}" "${CANON_SECRET_DIR}" "${RUN_ID}" \
  "http://127.0.0.1:${MEGA2_PORT}" \
  "http://127.0.0.1:${MEGAUI_PORT}" \
  "http://127.0.0.1:${ORION_PORT}" <<'PY'
import json
import os
import re
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

state_dir = Path(sys.argv[1]).resolve()
secret_dir = Path(sys.argv[2]).resolve()
run_id = sys.argv[3]
mega2_base = sys.argv[4].rstrip("/")
megaui_base = sys.argv[5].rstrip("/")
orion_base = sys.argv[6].rstrip("/")

cl_webhook_secret = (secret_dir / "orion_mega2_cl_webhook_secret").read_text(encoding="utf-8").strip()
dev_cookie = (secret_dir / "dev_cookie").read_text(encoding="utf-8").strip()
ro_cookie = (secret_dir / "ro_cookie").read_text(encoding="utf-8").strip()
dev_pat = (secret_dir / "dev_pat").read_text(encoding="utf-8").strip()

class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None

opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())

def http_req(method: str, url: str, body=None, headers=None, timeout: int = 20):
    hdrs = {}
    if headers:
        hdrs.update(headers)
    data = None
    if body is not None:
        data = json.dumps(body).encode("utf-8")
        hdrs.setdefault("Content-Type", "application/json")
    req = urllib.request.Request(url, data=data, headers=hdrs, method=method)
    try:
        with opener.open(req, timeout=timeout) as resp:
            raw = resp.read().decode("utf-8", errors="replace")
            return resp.status, resp.headers, raw
    except urllib.error.HTTPError as err:
        raw = err.read().decode("utf-8", errors="replace")
        return err.code, err.headers, raw

def redact_text(text: str) -> str:
    out = text
    for secret in (dev_pat, dev_cookie, ro_cookie, cl_webhook_secret):
        if secret:
            out = out.replace(secret, "***REDACTED***")
    out = re.sub(r"(https?://)[^/\s@]+@", r"\1***REDACTED***@", out)
    return out

def run_cmd(cmd, cwd=None, check=True, timeout: int = 120, extra_env=None, stdin_text=None):
    env = os.environ.copy()
    env["GIT_TERMINAL_PROMPT"] = "0"
    env["NO_COLOR"] = "1"
    if extra_env:
        env.update(extra_env)
    subcmd = cmd[1] if len(cmd) > 1 and "://" not in str(cmd[1]) and "@" not in str(cmd[1]) else "<arg>"
    try:
        proc = subprocess.run(
            cmd,
            cwd=cwd,
            env=env,
            input=stdin_text,
            capture_output=True,
            text=True,
            timeout=timeout,
        )
    except subprocess.TimeoutExpired:
        raise RuntimeError(f"command {cmd[0]} {subcmd} timed out after {timeout}s") from None
    if check and proc.returncode != 0:
        redacted_out = redact_text(proc.stdout)[-400:]
        redacted_err = redact_text(proc.stderr)[-400:]
        raise RuntimeError(
            f"command {cmd[0]} {subcmd} failed (rc={proc.returncode}): "
            f"stdout={redacted_out} stderr={redacted_err}"
        )
    return proc

def wait_for(desc: str, timeout_secs: int, fn):
    deadline = time.monotonic() + timeout_secs
    last_err = None
    while time.monotonic() < deadline:
        try:
            res = fn()
            if res is not None:
                return res
        except Exception as err:
            last_err = err
        time.sleep(2)
    raise RuntimeError(f"timed out after {timeout_secs}s waiting for {desc}; last={last_err}")

# 1. Verify Orion2 readiness
print("[cl-e2e] verifying /v1/ready and registering Orion2 CL webhook in mega2")
code, _, _ = http_req("GET", f"{orion_base}/v1/ready")
if code != 200:
    raise RuntimeError(f"orion-server /v1/ready returned {code}")

# 2. Register Orion2 CL webhook in mega2
code, _, raw = http_req(
    "POST",
    f"{mega2_base}/api/v1/webhooks",
    body={
        "target_url": "http://orion-server:8080/v1/integrations/mega2/cl-webhooks",
        "secret": cl_webhook_secret,
        "event_types": ["cl.created", "cl.updated"],
        "active": True,
    },
    headers={"Cookie": dev_cookie},
)
if code != 200:
    raise RuntimeError(f"mega2 webhook registration failed: HTTP {code} {raw[:300]}")
print("[cl-e2e] registered Orion2 CL webhook in mega2")

def unwrap_data(raw: str):
    parsed = json.loads(raw)
    if isinstance(parsed, dict) and "data" in parsed:
        return parsed["data"]
    return parsed

# Verify orion-worker is online via megaui BFF /api/mega/orion/workers/status
def check_worker_online():
    c, _, body = http_req(
        "GET",
        f"{megaui_base}/api/mega/orion/workers/status",
        headers={"Cookie": dev_cookie},
    )
    if c != 200:
        return None
    parsed = unwrap_data(body)
    items = (parsed.get("items") or []) if isinstance(parsed, dict) else []
    for item in items:
        if item.get("status") in ("online", "idle", "busy", "connected", "active"):
            return item
    return None

worker_info = wait_for("orion-worker online status", 60, check_worker_online)
print(f"[cl-e2e] orion-worker online: worker_id={worker_info.get('worker_id')} status={worker_info.get('status')}")

# ---- STEP 1: Push CL with .buckconfig + rules.bzl + BUCK via real libra ----
print("[cl-e2e] Step 1: creating CL via real libra push with offline Starlark Buck2 fixture")
work_repo = state_dir / "libra-cl-repo"
if work_repo.exists():
    shutil.rmtree(work_repo)
work_repo.mkdir(parents=True, exist_ok=True)

# Isolate Libra auth state in 0700 secret_dir and login via stdin --with-token
# (never embed PAT in remote URL or process argv).
libra_auth_dir = secret_dir / "libra-auth"
libra_auth_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
os.chmod(libra_auth_dir, 0o700)
libra_env = {
    "HOME": str(libra_auth_dir),
    "XDG_CONFIG_HOME": str(libra_auth_dir / "config"),
    "XDG_DATA_HOME": str(libra_auth_dir / "data"),
    "XDG_STATE_HOME": str(libra_auth_dir / "state"),
    "XDG_CACHE_HOME": str(libra_auth_dir / "cache"),
}

libra_host = f"127.0.0.1:{mega2_base.rsplit(':', 1)[1]}"
remote_url = f"http://{libra_host}/project"
run_cmd(["libra", "init", "--vault", "false"], cwd=work_repo, extra_env=libra_env)
run_cmd(["libra", "remote", "add", "origin", remote_url], cwd=work_repo, extra_env=libra_env)
run_cmd(
    ["libra", "auth", "login", "--host", libra_host, "--username", "clbdev", "--with-token"],
    cwd=work_repo,
    extra_env=libra_env,
    stdin_text=dev_pat + "\n",
)
run_cmd(["libra", "fetch", "origin"], cwd=work_repo, extra_env=libra_env)
run_cmd(["libra", "switch", "-c", "cl-e2e", "origin/main"], cwd=work_repo, extra_env=libra_env)

(work_repo / ".buckconfig").write_text("[cells]\nroot = .\n\n[buildfile]\nname = BUCK\n", encoding="utf-8")
(work_repo / "rules.bzl").write_text(
    'def _cl_cmd_impl(ctx: AnalysisContext) -> list[Provider]:\n'
    '    out = ctx.actions.declare_output(ctx.attrs.out)\n'
    '    cmd = cmd_args(["/bin/sh", "-c", ctx.attrs.cmd, "--", out.as_output()])\n'
    '    ctx.actions.run(cmd, category = "cl_cmd")\n'
    '    return [DefaultInfo(default_output = out)]\n\n'
    'cl_cmd = rule(impl = _cl_cmd_impl, attrs = {"cmd": attrs.string(), "out": attrs.string()})\n',
    encoding="utf-8",
)
(work_repo / "BUCK").write_text(
    'load(":rules.bzl", "cl_cmd")\n\n'
    'print("CL_E2E_BUCK2_STEP1_LOG_OK")\n\n'
    'cl_cmd(\n'
    '    name = "app",\n'
    '    out = "app.txt",\n'
    '    cmd = \'printf "cl-e2e-step1-ok\\\\n" > "$1"\',\n'
    ')\n',
    encoding="utf-8",
)

run_cmd(["libra", "config", "user.name", "clbdev"], cwd=work_repo, extra_env=libra_env)
run_cmd(["libra", "config", "user.email", f"clbdev-{run_id}@clb36.local"], cwd=work_repo, extra_env=libra_env)
run_cmd(["libra", "add", ".buckconfig", "rules.bzl", "BUCK"], cwd=work_repo, extra_env=libra_env)
run_cmd(["libra", "commit", "-m", f"cl-e2e step 1 passing buck2 ({run_id})"], cwd=work_repo, extra_env=libra_env)
run_cmd(["libra", "push", "origin", "cl-e2e:main"], cwd=work_repo, extra_env=libra_env)

# Discover the created CL link in mega2
def get_open_cl():
    c, _, body = http_req(
        "POST",
        f"{mega2_base}/api/v1/cl/list",
        body={"pagination": {"page": 1, "per_page": 20}, "additional": {"status": "open", "asc": False}},
        headers={"Cookie": dev_cookie},
    )
    if c != 200:
        return None
    items = (json.loads(body).get("data") or {}).get("items") or []
    return items[0] if items else None

cl_item = wait_for("open CL in mega2", 30, get_open_cl)
cl_link = cl_item["link"]
print(f"[cl-e2e] created CL link={cl_link} head_revision={cl_item.get('head_revision')}")

def get_merge_box():
    c, _, body = http_req(
        "GET",
        f"{mega2_base}/api/v1/cl/{cl_link}/merge-box",
        headers={"Cookie": dev_cookie},
    )
    if c != 200:
        raise RuntimeError(f"merge-box HTTP {c}: {body[:200]}")
    return json.loads(body)["data"]

def find_ci_cond(mb):
    reqs = mb.get("merge_requirements") or {}
    for cond in reqs.get("conditions") or []:
        if cond.get("type") == "CiStatus":
            return cond
    return None

def wait_ci_state(expected_result: str, min_rev: int, expected_mb_state: str | None = None):
    def _poll():
        mb = get_merge_box()
        cond = find_ci_cond(mb)
        if not cond:
            return None
        rev = cond.get("head_revision") or 0
        if rev < min_rev:
            return None
        if cond.get("result") != expected_result:
            return None
        # ConditionResult::from_status maps RUNNING/INVALIDATED to FAILED while
        # exposing the exact DB status in raw_status; wait for exact raw_status
        # so FAILED waits for the build to finish rather than matching RUNNING.
        if cond.get("raw_status") != expected_result:
            return None
        if expected_mb_state is not None:
            actual_mb = (mb.get("merge_requirements") or {}).get("state")
            if actual_mb != expected_mb_state:
                return None
        return mb, cond
    return wait_for(f"CI {expected_result} (rev>={min_rev})", 180, _poll)

mb1, ci1 = wait_ci_state("PASSED", 1, "MERGEABLE")
print(f"[cl-e2e] Step 1 PASS: mega2 Merge Box CiStatus={ci1['result']} head_revision={ci1.get('head_revision')} state={mb1['merge_requirements']['state']}")

# ---- STEP 2: megaui real session BFF & SSE ----
print("[cl-e2e] Step 2: verifying megaui BFF (/api/mega/cls, /cls/1, /cls/1/checks) & live SSE logs")
code, _, raw = http_req("GET", f"{megaui_base}/api/mega/cls", headers={"Cookie": dev_cookie})
if code != 200:
    raise RuntimeError(f"GET /api/mega/cls failed: HTTP {code} {raw[:300]}")
cls_list = unwrap_data(raw)
if not isinstance(cls_list, list) or not cls_list or cls_list[0].get("number") != 1:
    raise RuntimeError(f"expected CL #1 in /api/mega/cls, got: {str(cls_list)[:300]}")
if cls_list[0].get("ci") != "passing":
    raise RuntimeError(f"expected CL #1 ci=passing, got: {cls_list[0].get('ci')}")

code, _, raw = http_req("GET", f"{megaui_base}/api/mega/cls/1", headers={"Cookie": dev_cookie})
if code != 200:
    raise RuntimeError(f"GET /api/mega/cls/1 failed: HTTP {code} {raw[:300]}")
cl_detail = unwrap_data(raw)
if cl_detail.get("ci") != "passing" or cl_detail.get("merge") != "queue-ready":
    raise RuntimeError(f"unexpected CL #1 detail state: ci={cl_detail.get('ci')} merge={cl_detail.get('merge')}")

code, _, raw = http_req("GET", f"{megaui_base}/api/mega/cls/1/checks", headers={"Cookie": dev_cookie})
if code != 200:
    raise RuntimeError(f"GET /api/mega/cls/1/checks failed: HTTP {code} {raw[:300]}")
checks_view = unwrap_data(raw)
latest_task = checks_view.get("latestTask") or {}
attempt_id = latest_task.get("attempt_id") or latest_task.get("latest_attempt_id")
if not attempt_id or checks_view.get("headRevision") != 1:
    raise RuntimeError(f"unexpected /cls/1/checks payload: {checks_view}")

# Verify SSE log streaming through megaui BFF (must stream real Buck2 log chunks)
sse_req = urllib.request.Request(
    f"{megaui_base}/api/mega/orion/attempts/{attempt_id}/logs",
    headers={"Cookie": dev_cookie, "Accept": "text/event-stream"},
    method="GET",
)
sse_chunks = []
chunk_payloads = []
saw_complete = False
sse_deadline = time.monotonic() + 30
with opener.open(sse_req, timeout=30) as sse_resp:
    ctype = sse_resp.headers.get("Content-Type", "")
    if "text/event-stream" not in ctype:
        raise RuntimeError(f"expected text/event-stream, got {ctype!r}")
    for _ in range(500):
        if time.monotonic() > sse_deadline:
            raise RuntimeError("timed out reading SSE log stream")
        line = sse_resp.readline().decode("utf-8", errors="replace")
        if not line:
            break
        sse_chunks.append(line)
        if line.startswith("data:"):
            payload_str = line[5:].strip()
            if payload_str.startswith("{"):
                try:
                    ev = json.loads(payload_str)
                    if ev.get("type") == "log.chunk" and isinstance(ev.get("data"), str):
                        chunk_payloads.append(ev["data"])
                    elif ev.get("type") == "log.complete":
                        saw_complete = True
                        break
                except json.JSONDecodeError:
                    pass
sse_text = "".join(sse_chunks)
combined_log = "".join(chunk_payloads)
if not chunk_payloads:
    raise RuntimeError(f"SSE stream delivered zero log.chunk events: {sse_text[:400]}")
if "CL_E2E_BUCK2_STEP1_LOG_OK" not in combined_log or "BUILD SUCCEEDED" not in combined_log:
    raise RuntimeError(
        f"SSE log.chunk payload missing real Buck2 output markers (CL_E2E_BUCK2_STEP1_LOG_OK / BUILD SUCCEEDED): "
        f"{combined_log[:400]!r}"
    )
if not saw_complete:
    raise RuntimeError(f"SSE stream ended without log.complete event ({len(chunk_payloads)} chunks received)")
print(f"[cl-e2e] Step 2 PASS: /api/mega/cls/1/checks & SSE stream verified (attempt_id={attempt_id}, chunks={len(chunk_payloads)}, {len(combined_log)} log bytes)")

# ---- STEP 3: CSRF, enforced Cedar authz & idempotent trigger ----
print("[cl-e2e] Step 3: verifying CSRF, enforced Cedar read/write separation, and idempotent trigger")

# 3a. Readonly user CAN read checks (viewRepo allowed)
code, _, raw = http_req("GET", f"{megaui_base}/api/mega/cls/1/checks", headers={"Cookie": ro_cookie})
if code != 200:
    raise RuntimeError(f"readonly user should read /cls/1/checks (viewRepo), got HTTP {code} {raw[:200]}")

# 3b. Missing Origin -> 403
code, _, raw = http_req(
    "POST",
    f"{megaui_base}/api/mega/cls/1/checks/trigger",
    body={},
    headers={"Cookie": dev_cookie, "Idempotency-Key": f"idem-no-origin-{run_id}"},
)
if code != 403:
    raise RuntimeError(f"expected 403 for missing Origin, got HTTP {code} {raw[:200]}")

# 3c. Spoofed Host + spoofed Origin -> 403
code, _, raw = http_req(
    "POST",
    f"{megaui_base}/api/mega/cls/1/checks/trigger",
    body={},
    headers={
        "Cookie": dev_cookie,
        "Host": "evil.invalid",
        "Origin": "http://evil.invalid",
        "Idempotency-Key": f"idem-spoof-{run_id}",
    },
)
if code != 403:
    raise RuntimeError(f"expected 403 for spoofed Host/Origin, got HTTP {code} {raw[:200]}")

# 3d. Readonly user trigger with valid Origin -> 403 (Cedar editMergeRequest denied)
code, _, raw = http_req(
    "POST",
    f"{megaui_base}/api/mega/cls/1/checks/trigger",
    body={},
    headers={
        "Cookie": ro_cookie,
        "Origin": megaui_base,
        "Idempotency-Key": f"idem-ro-{run_id}",
    },
)
if code != 403:
    raise RuntimeError(f"expected 403 for readonly user trigger, got HTTP {code} {raw[:200]}")

# 3e. Missing Idempotency-Key -> 400
code, _, raw = http_req(
    "POST",
    f"{megaui_base}/api/mega/cls/1/checks/trigger",
    body={},
    headers={"Cookie": dev_cookie, "Origin": megaui_base},
)
if code != 400:
    raise RuntimeError(f"expected 400 for missing Idempotency-Key, got HTTP {code} {raw[:200]}")

# 3f. Authorized dev trigger + idempotent replay returns same task_id
trigger_key = f"idem-trigger-{run_id}"
code, _, raw1 = http_req(
    "POST",
    f"{megaui_base}/api/mega/cls/1/checks/trigger",
    body={},
    headers={"Cookie": dev_cookie, "Origin": megaui_base, "Idempotency-Key": trigger_key},
)
if code not in (200, 202):
    raise RuntimeError(f"authorized trigger failed: HTTP {code} {raw1[:300]}")
trig1 = unwrap_data(raw1)
trig_task_id = trig1.get("taskId") or trig1.get("task_id")
if not trig_task_id:
    raise RuntimeError(f"trigger response missing task_id: {trig1}")

code, _, raw2 = http_req(
    "POST",
    f"{megaui_base}/api/mega/cls/1/checks/trigger",
    body={},
    headers={"Cookie": dev_cookie, "Origin": megaui_base, "Idempotency-Key": trigger_key},
)
if code not in (200, 202):
    raise RuntimeError(f"idempotent replay failed: HTTP {code} {raw2[:300]}")
trig2 = unwrap_data(raw2)
trig_task_id_2 = trig2.get("taskId") or trig2.get("task_id")
if trig_task_id_2 != trig_task_id:
    raise RuntimeError(f"idempotent replay returned different task_id: {trig_task_id} != {trig_task_id_2}")

# Wait for manually triggered task to complete before Step 4
def wait_task_done():
    c, _, b = http_req(
        "GET",
        f"{megaui_base}/api/mega/orion/tasks/{trig_task_id}",
        headers={"Cookie": dev_cookie},
    )
    if c != 200:
        return None
    d = unwrap_data(b)
    if d.get("status") in ("succeeded", "failed", "cancelled"):
        return d
    return None

trig_done = wait_for("manual trigger task completion", 180, wait_task_done)
if trig_done.get("status") != "succeeded":
    raise RuntimeError(f"manual trigger task did not succeed: {trig_done}")
print(f"[cl-e2e] Step 3 PASS: CSRF/Cedar/Idempotency verified (task_id={trig_task_id}, status=succeeded)")

# ---- STEP 4: Broken push -> head_revision++ + invalidate CI + FAILED + B3 merge block ----
print("[cl-e2e] Step 4: pushing broken BUCK to same CL, verifying invalidation, FAILED CI, and merge block")
(work_repo / "BUCK").write_text(
    'load(":rules.bzl", "cl_cmd")\n\n'
    'cl_cmd(\n'
    '    name = "app",\n'
    '    out = "app.txt",\n'
    '    cmd = \'echo "CL_E2E_STEP4_INTENTIONAL_FAIL" >&2; exit 1\',\n'
    ')\n',
    encoding="utf-8",
)
run_cmd(["libra", "add", "BUCK"], cwd=work_repo, extra_env=libra_env)
run_cmd(["libra", "commit", "-m", f"cl-e2e step 4 broken buck2 ({run_id})"], cwd=work_repo, extra_env=libra_env)
run_cmd(["libra", "push", "origin", "cl-e2e:main"], cwd=work_repo, extra_env=libra_env)

# Immediately verify old rev=1 PASSED was invalidated (either head_revision >= 2 or result != PASSED)
code, _, det_raw = http_req("GET", f"{mega2_base}/api/v1/cl/{cl_link}/detail", headers={"Cookie": dev_cookie})
if code != 200:
    raise RuntimeError(f"CL detail failed after broken push: HTTP {code} {det_raw[:200]}")
rev_after_break = json.loads(det_raw)["data"].get("head_revision") or 0
if rev_after_break < 2:
    raise RuntimeError(f"expected head_revision >= 2 after broken push, got {rev_after_break}")

mb_imm = get_merge_box()
if (mb_imm.get("merge_requirements") or {}).get("state") != "UNMERGEABLE":
    raise RuntimeError(f"expected UNMERGEABLE immediately after broken push, got: {mb_imm}")
ci_imm = find_ci_cond(mb_imm)
if not ci_imm:
    raise RuntimeError(f"missing CiStatus condition immediately after broken push: {mb_imm}")
imm_result = ci_imm.get("result")
imm_rev = ci_imm.get("head_revision")
imm_msg = str(ci_imm.get("message") or "")
invalidated_old = (
    imm_result == "FAILED"
    and ci_imm.get("ci_task_id") is None
    and ("INVALIDATED" in imm_msg.upper() or imm_rev == rev_after_break - 1)
)
advanced_new = imm_rev == rev_after_break and imm_result in ("PENDING", "FAILED")
if not (invalidated_old or advanced_new):
    raise RuntimeError(
        f"expected invalidated old CI or new rev={rev_after_break} PENDING/FAILED immediately after broken push, got: {ci_imm}"
    )
print(
    f"[cl-e2e] broken push invalidated old CI (head_revision={rev_after_break}, "
    f"immediate result={imm_result}, ci_rev={imm_rev}, msg={imm_msg!r})"
)

# Wait for new Buck2 build to fail and write FAILED
mb4, ci4 = wait_ci_state("FAILED", rev_after_break, "UNMERGEABLE")
print(f"[cl-e2e] Step 4 CI FAILED verified (head_revision={ci4.get('head_revision')}, state={mb4['merge_requirements']['state']})")

# Verify merge attempt via megaui AND direct mega2 is rejected specifically by CI/merge gate (HTTP 409)
code, _, raw = http_req(
    "POST",
    f"{megaui_base}/api/mega/cls/1/transition",
    body={"state": "merged"},
    headers={"Cookie": dev_cookie, "Origin": megaui_base},
)
if code != 409:
    raise RuntimeError(f"expected HTTP 409 merge gate rejection via megaui when CI FAILED, got HTTP {code} {raw[:300]}")
megaui_err_code = ((json.loads(raw).get("error") or {}).get("code") or "")
if megaui_err_code != "MEGA_CONFLICT":
    raise RuntimeError(f"expected MEGA_CONFLICT error code from megaui merge gate, got HTTP {code} {raw[:300]}")

code, _, raw = http_req(
    "POST",
    f"{mega2_base}/api/v1/cl/{cl_link}/merge",
    headers={"Cookie": dev_cookie},
)
if code != 409:
    raise RuntimeError(f"expected HTTP 409 direct merge gate rejection in mega2 when CI FAILED, got HTTP {code} {raw[:300]}")
if "ci status check is failed" not in raw.lower() or "expected passed" not in raw.lower():
    raise RuntimeError(f"mega2 direct merge rejection did not report CI gate failure: HTTP {code} {raw[:300]}")

# Confirm CL remains Open after blocked merge attempts
code, _, open_raw = http_req("GET", f"{mega2_base}/api/v1/cl/{cl_link}/detail", headers={"Cookie": dev_cookie})
if code != 200 or (json.loads(open_raw).get("data") or {}).get("status") != "Open":
    raise RuntimeError(f"CL must remain Open after blocked merge, got HTTP {code} {open_raw[:200]}")
print("[cl-e2e] Step 4 PASS: merge cleanly blocked by mega2/megaui CI gate while CI is FAILED")

# ---- STEP 5: Fix push -> pass & merge via megaui -> verify main ----
print("[cl-e2e] Step 5: pushing fixed BUCK + marker file, waiting for PASSED, and merging via megaui")
marker_name = f"cl_e2e_landed_{run_id}.txt"
(work_repo / marker_name).write_text(f"landed-via-cl-pipeline:{run_id}\n", encoding="utf-8")
(work_repo / "BUCK").write_text(
    'load(":rules.bzl", "cl_cmd")\n\n'
    'cl_cmd(\n'
    '    name = "app",\n'
    '    out = "app.txt",\n'
    '    cmd = \'printf "cl-e2e-step5-fixed-ok\\\\n" > "$1"; echo "CL_E2E_BUCK2_STEP5_LOG_OK"\',\n'
    ')\n',
    encoding="utf-8",
)
run_cmd(["libra", "add", "BUCK", marker_name], cwd=work_repo, extra_env=libra_env)
run_cmd(["libra", "commit", "-m", f"cl-e2e step 5 fix buck2 ({run_id})"], cwd=work_repo, extra_env=libra_env)
run_cmd(["libra", "push", "origin", "cl-e2e:main"], cwd=work_repo, extra_env=libra_env)

code, _, det_raw = http_req("GET", f"{mega2_base}/api/v1/cl/{cl_link}/detail", headers={"Cookie": dev_cookie})
if code != 200:
    raise RuntimeError(f"CL detail failed after fix push: HTTP {code} {det_raw[:200]}")
rev_after_fix = json.loads(det_raw)["data"].get("head_revision") or 0
if rev_after_fix <= rev_after_break:
    raise RuntimeError(f"expected head_revision > {rev_after_break} after fix push, got {rev_after_fix}")

mb5, ci5 = wait_ci_state("PASSED", rev_after_fix, "MERGEABLE")
print(f"[cl-e2e] Step 5 CI PASSED verified (head_revision={ci5.get('head_revision')}, state={mb5['merge_requirements']['state']})")

# Merge via megaui POST /api/mega/cls/1/transition with valid Origin
code, _, raw = http_req(
    "POST",
    f"{megaui_base}/api/mega/cls/1/transition",
    body={"state": "merged"},
    headers={"Cookie": dev_cookie, "Origin": megaui_base},
)
if code != 200:
    raise RuntimeError(f"megaui merge transition failed: HTTP {code} {raw[:300]}")
merged_cl = unwrap_data(raw)
if merged_cl.get("state") != "merged":
    raise RuntimeError(f"expected merged state from megaui transition, got: {merged_cl}")

# Verify mega2 CL status == Merged
code, _, det_raw = http_req("GET", f"{mega2_base}/api/v1/cl/{cl_link}/detail", headers={"Cookie": dev_cookie})
if code != 200:
    raise RuntimeError(f"mega2 detail after merge failed: HTTP {code} {det_raw[:200]}")
det_status = json.loads(det_raw)["data"].get("status")
if det_status != "Merged":
    raise RuntimeError(f"expected mega2 CL status Merged, got {det_status!r}")

# Verify new code actually landed on main
verify_repo = state_dir / "verify-main-repo"
if verify_repo.exists():
    shutil.rmtree(verify_repo)
run_cmd(["git", "clone", "--quiet", f"http://127.0.0.1:{mega2_base.rsplit(':', 1)[1]}/project", str(verify_repo)])
landed_file = verify_repo / marker_name
if not landed_file.is_file() or run_id not in landed_file.read_text(encoding="utf-8"):
    raise RuntimeError(f"merged marker file {marker_name} did not land on main")

print(f"[cl-e2e] Step 5 PASS: CL {cl_link} merged via megaui and {marker_name} landed on main!")
print("OK: ALL 5 STEPS OF CL-E2E-SMOKE PASSED")
PY
