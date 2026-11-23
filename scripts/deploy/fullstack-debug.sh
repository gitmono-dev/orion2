#!/usr/bin/env bash
set -euo pipefail

export PYTHONDONTWRITEBYTECODE=1

SCRIPT_PATH="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)/$(basename -- "${BASH_SOURCE[0]}")"
SCRIPT_DIR="$(dirname -- "${SCRIPT_PATH}")"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"
COMPOSE_FILE="${REPO_ROOT}/deploy/compose.fullstack-debug.yaml"
ISSUE_TOKEN_SCRIPT="${REPO_ROOT}/scripts/deploy/issue-token.py"
FIXTURE_DIR="${REPO_ROOT}/crates/orion-worker/tests/fixtures/minimal_buck2"
CLEANUP_HELPER_IMAGE="postgres:15-alpine@sha256:fe0737ba566a2c5b2a28f34433c0a423261900ec17b9bf7ad115e1aae7e57f1b"

usage() {
  cat >&2 <<'EOF'
Usage:
  RUN_ID=<id> bash scripts/deploy/fullstack-debug.sh up
  RUN_ID=<id> bash scripts/deploy/fullstack-debug.sh down
  RUN_ID=<id> bash scripts/deploy/fullstack-debug.sh smoke [--backend scorpiofs|libra]
EOF
}

if [[ $# -lt 1 ]]; then
  usage
  exit 2
fi

SUBCMD="$1"
shift

SMOKE_BACKEND="${ORION_WORKER_WORKSPACE_BACKEND:-scorpiofs}"

case "${SUBCMD}" in
  -h|--help)
    usage
    exit 0
    ;;
  up|down)
    if [[ $# -gt 0 ]]; then
      echo "ERROR: unexpected argument for '${SUBCMD}': $1" >&2
      usage
      exit 2
    fi
    ;;
  smoke)
    while [[ $# -gt 0 ]]; do
      case "$1" in
        --backend)
          if [[ $# -lt 2 ]]; then
            echo "ERROR: --backend requires an argument (scorpiofs|libra)" >&2
            usage
            exit 2
          fi
          SMOKE_BACKEND="$2"
          shift 2
          ;;
        --backend=*)
          SMOKE_BACKEND="${1#*=}"
          shift
          ;;
        *)
          echo "ERROR: unexpected argument for 'smoke': $1" >&2
          usage
          exit 2
          ;;
      esac
    done
    case "${SMOKE_BACKEND}" in
      scorpiofs|libra) ;;
      *)
        echo "ERROR: unsupported --backend '${SMOKE_BACKEND}' (expected scorpiofs or libra)" >&2
        usage
        exit 2
        ;;
    esac
    ;;
  *)
    echo "ERROR: unknown subcommand '${SUBCMD}'" >&2
    usage
    exit 2
    ;;
esac

# Validate RUN_ID before touching anything
if [[ -z "${RUN_ID:-}" ]]; then
  echo "ERROR: RUN_ID is required (format: ^[a-z0-9][a-z0-9-]{0,48}$)" >&2
  exit 1
fi
if [[ ! "${RUN_ID}" =~ ^[a-z0-9][a-z0-9-]{0,48}$ ]]; then
  echo "ERROR: invalid RUN_ID '${RUN_ID}' (must match ^[a-z0-9][a-z0-9-]{0,48}$)" >&2
  exit 1
fi

PROJECT_NAME="orion2-${RUN_ID}"
STATE_DIR="${REPO_ROOT}/.tmp/test-infra/fullstack-debug/${RUN_ID}"
SECRET_DIR="${STATE_DIR}/secrets"
RUNTIME_ENV="${STATE_DIR}/runtime.env"
STORE_META_FILE="${STATE_DIR}/store-dir.path"

check_dep_02() {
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
  for cmd in python3 findmnt realpath; do
    if ! command -v "${cmd}" >/dev/null 2>&1; then
      echo "BLOCKED: DEP-02 (required host tool missing: ${cmd})" >&2
      exit 2
    fi
  done
}

check_dep_wk_04() {
  local store_dir="$1"
  if [[ ! -c /dev/fuse ]]; then
    echo "BLOCKED: DEP-WK-04 (/dev/fuse character device not available)" >&2
    exit 2
  fi
  if [[ ! -r /dev/fuse || ! -w /dev/fuse ]]; then
    echo "BLOCKED: DEP-WK-04 (/dev/fuse is not readable/writable by current user)" >&2
    exit 2
  fi
  if [[ ! -f "${REPO_ROOT}/../scorpiofs/Dockerfile" ]]; then
    echo "BLOCKED: DEP-WK-04 (missing sibling ../scorpiofs/Dockerfile)" >&2
    exit 2
  fi
  if [[ ! -f "${REPO_ROOT}/../libra/Cargo.toml" ]]; then
    echo "BLOCKED: DEP-WK-04 (missing sibling ../libra/Cargo.toml)" >&2
    exit 2
  fi

  local check_parent="${store_dir}"
  while [[ ! -e "${check_parent}" ]]; do
    local next_parent
    next_parent="$(dirname -- "${check_parent}")"
    if [[ "${next_parent}" == "${check_parent}" ]]; then
      break
    fi
    check_parent="${next_parent}"
  done

  local canon_store
  canon_store="$(realpath -m -- "${store_dir}")"
  if [[ "${canon_store}" == "/var/lib/docker/volumes" || "${canon_store}" == /var/lib/docker/volumes/* ]]; then
    echo "BLOCKED: DEP-WK-04 (SCORPIO_HOST_STORE_DIR must not reside under /var/lib/docker/volumes: ${canon_store})" >&2
    exit 2
  fi

  local propagation
  propagation="$(findmnt -no PROPAGATION -T "${check_parent}" 2>/dev/null || true)"
  if [[ ! ",${propagation}," =~ (^|[,[:space:]])shared([,[:space:]]|$) ]]; then
    echo "BLOCKED: DEP-WK-04 (parent mount of ${store_dir} does not have shared propagation; got '${propagation}')" >&2
    exit 2
  fi
}

check_dep_wk_05() {
  if [[ ! -f "${REPO_ROOT}/../mega2/Dockerfile" ]]; then
    echo "BLOCKED: DEP-WK-05 (missing sibling ../mega2/Dockerfile)" >&2
    exit 2
  fi
  if [[ ! -f "${REPO_ROOT}/../megaui/apps/web/Dockerfile" ]]; then
    echo "BLOCKED: DEP-WK-05 (missing sibling ../megaui/apps/web/Dockerfile)" >&2
    exit 2
  fi
  if [[ ! -f "${REPO_ROOT}/../megaui/apps/collab-server/Dockerfile" ]]; then
    echo "BLOCKED: DEP-WK-05 (missing sibling ../megaui/apps/collab-server/Dockerfile)" >&2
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
      docker run --rm --network none --user 0:0 \
        -v "${canon_target}:/cleanup-target" \
        --entrypoint /bin/sh \
        "${CLEANUP_HELPER_IMAGE}" \
        -c 'rm -rf /cleanup-target/* /cleanup-target/.[!.]* /cleanup-target/..?*' >/dev/null 2>&1 || true
    fi
    rm -rf -- "${target_dir}" || true
  fi
  [[ ! -e "${target_dir}" ]]
}

cmd_up() {
  check_dep_02

  local store_dir
  if [[ -n "${SCORPIO_HOST_STORE_DIR:-}" ]]; then
    store_dir="${SCORPIO_HOST_STORE_DIR%/}/orion2-${RUN_ID}"
  else
    store_dir="${STATE_DIR}/scorpio-store"
  fi

  check_dep_wk_04 "${store_dir}"
  check_dep_wk_05

  # Refuse to clobber an existing project or state directory for the same RUN_ID
  local existing_containers existing_volumes existing_networks
  existing_containers="$(docker ps -aq --filter "label=com.docker.compose.project=${PROJECT_NAME}")"
  existing_volumes="$(docker volume ls -q --filter "label=com.docker.compose.project=${PROJECT_NAME}")"
  existing_networks="$(docker network ls -q --filter "label=com.docker.compose.project=${PROJECT_NAME}")"
  if [[ -n "${existing_containers}" || -n "${existing_volumes}" || -n "${existing_networks}" ]]; then
    echo "ERROR: Compose project '${PROJECT_NAME}' already has existing Docker resources; run down first or use a fresh RUN_ID" >&2
    exit 1
  fi

  local state_parent
  state_parent="$(dirname -- "${STATE_DIR}")"
  mkdir -p -- "${state_parent}"
  if ! (umask 077 && mkdir -m 0700 -- "${STATE_DIR}"); then
    echo "ERROR: state directory '${STATE_DIR}' already exists; run down first or use a fresh RUN_ID" >&2
    exit 1
  fi

  local store_parent
  store_parent="$(dirname -- "${store_dir}")"
  mkdir -p -- "${store_parent}"
  if ! mkdir -m 0755 -- "${store_dir}"; then
    rm -rf -- "${STATE_DIR}" || true
    echo "ERROR: store directory '${store_dir}' already exists; refusing to clobber" >&2
    exit 1
  fi

  (umask 077 && mkdir -m 0700 -- "${SECRET_DIR}")
  chmod 700 "${STATE_DIR}" "${SECRET_DIR}"
  chmod 755 "${store_dir}"

  local canon_store_dir
  canon_store_dir="$(realpath -- "${store_dir}")"
  (umask 077 && printf '%s\n' "${canon_store_dir}" >"${STORE_META_FILE}")
  chmod 600 "${STORE_META_FILE}"

  local megaui_port="${MEGAUI_HOST_PORT:-7001}"
  local collab_port="${MEGAUI_COLLAB_HOST_PORT:-7002}"
  local orion_port="${ORION_SERVER_HOST_PORT:-8080}"
  local mega2_port="${MEGA2_HOST_PORT:-9000}"
  local scorpio_port="${SCORPIO_HOST_PORT:-2725}"
  local worker_backend="${ORION_WORKER_WORKSPACE_BACKEND:-scorpiofs}"

  python3 - "${SECRET_DIR}" "${RUNTIME_ENV}" "${canon_store_dir}" "${RUN_ID}" \
    "${megaui_port}" "${collab_port}" "${orion_port}" "${mega2_port}" "${scorpio_port}" "${worker_backend}" <<'PY'
import os
import secrets
import sys
import uuid
from pathlib import Path

secret_dir = Path(sys.argv[1]).resolve()
runtime_env = Path(sys.argv[2])
store_dir = Path(sys.argv[3]).resolve()
run_id = sys.argv[4]
megaui_port = sys.argv[5]
collab_port = sys.argv[6]
orion_port = sys.argv[7]
mega2_port = sys.argv[8]
scorpio_port = sys.argv[9]
worker_backend = sys.argv[10]

# URI-safe hex-only credentials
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

env_lines = [
    f"ORION_SECRET_DIR={secret_dir}",
    f"SCORPIO_HOST_STORE_DIR={store_dir}",
    f"MEGA2_PG_USER=mega2",
    f"MEGA2_PG_DB=mega2",
    f"MEGA2_PG_PASSWORD={mega2_pg_pass}",
    f"MEGA2_S3_BUCKET=mega2",
    f"MEGA2_S3_ACCESS_KEY={mega2_s3_ak}",
    f"MEGA2_S3_SECRET_KEY={mega2_s3_sk}",
    f"MEGA2_MST2_INSTANCE_UUID={uuid.uuid4()}",
    f"MEGAUI_PG_DB=megaui",
    f"MEGAUI_AUTH_SECRET={megaui_auth_secret}",
    f"MEGAUI_COLLAB_TOKEN={megaui_collab_token}",
    f"MEGAUI_MAIL_BEARER={megaui_mail_bearer}",
    f"ORION_PG_USER=orion2",
    f"ORION_PG_DB=orion2",
    f"ORION_PG_PASSWORD={orion_pg_pass}",
    f"ORION_S3_BUCKET=orion2",
    f"ORION_S3_ACCESS_KEY={orion_s3_admin_ak}",
    f"ORION_S3_SECRET_KEY={orion_s3_admin_sk}",
    f"ORION_LOCK_KEY=orion2-{run_id}",
    f"ORION_JWT_ISSUER=https://orion2.internal/issuer",
    f"ORION_JWT_AUDIENCE=orion.v1.server",
    f"ORION_JWT_CURRENT_KEY_ID=orion2-current",
    f"ORION_WORKER_ID=worker-{run_id}",
    f"ORION_WORKER_ENVIRONMENT_ID=env-fullstack-1",
    f"ORION_WORKER_HOSTNAME=orion-worker",
    f"ORION_WORKER_WORKSPACE_BACKEND={worker_backend}",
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

  if [[ "${FULLSTACK_TEST_FAIL_AFTER_DATA_SERVICES:-0}" == "1" ]]; then
    echo "[fullstack-debug] starting data-plane services only for partial-up hook (project=${PROJECT_NAME})"
    run_compose "${RUNTIME_ENV}" up -d --wait mega2-postgres mega2-redis mega2-rustfs orion-postgres orion-rustfs
    (umask 077 && printf 'partial-up-simulated run_id=%s\n' "${RUN_ID}" >"${STATE_DIR}/partial-up.marker")
    echo "PARTIAL_UP_SIMULATED"
    exit 42
  fi

  echo "[fullstack-debug] starting full-stack debug topology (project=${PROJECT_NAME}, backend=${worker_backend})"
  run_compose "${RUNTIME_ENV}" up -d --build --wait

  cat <<EOF
[fullstack-debug] stack is ready (project=${PROJECT_NAME}):
  MegaUI Web:       http://127.0.0.1:${megaui_port}
  MegaUI Collab:    http://127.0.0.1:${collab_port}/health
  Orion2 Server:    http://127.0.0.1:${orion_port}/v1/ready
  Mega2 (MST/2):    http://127.0.0.1:${mega2_port}/api/v2/snapshots/capabilities
  ScorpioFS:        http://127.0.0.1:${scorpio_port}/health
To tear down from any shell:
  RUN_ID=${RUN_ID} bash scripts/deploy/fullstack-debug.sh down
EOF
}

TEMP_PLACEHOLDER_ENV=""

cleanup_placeholder() {
  if [[ -n "${TEMP_PLACEHOLDER_ENV:-}" && -f "${TEMP_PLACEHOLDER_ENV}" ]]; then
    rm -f -- "${TEMP_PLACEHOLDER_ENV}" || true
  fi
}

cmd_down() {
  check_dep_02

  local env_file=""
  TEMP_PLACEHOLDER_ENV=""
  trap cleanup_placeholder EXIT

  local recorded_store_dir=""
  if [[ -f "${STORE_META_FILE}" ]]; then
    recorded_store_dir="$(head -n 1 -- "${STORE_META_FILE}" 2>/dev/null || true)"
  fi

  if [[ -f "${RUNTIME_ENV}" ]]; then
    env_file="${RUNTIME_ENV}"
    if [[ -z "${recorded_store_dir}" ]]; then
      recorded_store_dir="$(sed -n 's/^SCORPIO_HOST_STORE_DIR=//p' "${RUNTIME_ENV}" | head -n 1 || true)"
    fi
  else
    TEMP_PLACEHOLDER_ENV="$(mktemp)"
    chmod 600 "${TEMP_PLACEHOLDER_ENV}"
    cat >"${TEMP_PLACEHOLDER_ENV}" <<'EOF'
ORION_SECRET_DIR=/tmp/orion2-down-placeholder-secrets
SCORPIO_HOST_STORE_DIR=/tmp/orion2-down-placeholder-store
MEGA2_PG_PASSWORD=placeholder-not-used-on-down
MEGA2_S3_ACCESS_KEY=placeholder-not-used-on-down
MEGA2_S3_SECRET_KEY=placeholder-not-used-on-down
MEGAUI_AUTH_SECRET=placeholder-not-used-on-down-32bytes
MEGAUI_COLLAB_TOKEN=placeholder-not-used-on-down
MEGAUI_MAIL_BEARER=placeholder-not-used-on-down
ORION_PG_PASSWORD=placeholder-not-used-on-down
ORION_S3_ACCESS_KEY=placeholder-not-used-on-down
ORION_S3_SECRET_KEY=placeholder-not-used-on-down
EOF
    env_file="${TEMP_PLACEHOLDER_ENV}"
  fi

  local rc=0
  set +e
  run_compose "${env_file}" down -v --remove-orphans
  local down_rc=$?
  if [[ "${down_rc}" -ne 0 ]]; then
    echo "ERROR: docker compose down -v failed (rc=${down_rc}) for ${PROJECT_NAME}" >&2
    rc=1
  fi

  local rem_containers="" rem_volumes="" rem_networks=""
  local c_rc=0 v_rc=0 n_rc=0
  rem_containers="$(docker ps -aq --filter "label=com.docker.compose.project=${PROJECT_NAME}")"
  c_rc=$?
  rem_volumes="$(docker volume ls -q --filter "label=com.docker.compose.project=${PROJECT_NAME}")"
  v_rc=$?
  rem_networks="$(docker network ls -q --filter "label=com.docker.compose.project=${PROJECT_NAME}")"
  n_rc=$?
  set -e

  if [[ "${c_rc}" -ne 0 || "${v_rc}" -ne 0 || "${n_rc}" -ne 0 ]]; then
    echo "ERROR: failed to verify Docker cleanup for ${PROJECT_NAME} (ps_rc=${c_rc} vol_rc=${v_rc} net_rc=${n_rc}); preserving ${STATE_DIR}" >&2
    exit 1
  fi
  if [[ -n "${rem_containers}" || -n "${rem_volumes}" || -n "${rem_networks}" ]]; then
    echo "ERROR: residual Docker resources remain for ${PROJECT_NAME} (containers='${rem_containers}' volumes='${rem_volumes}' networks='${rem_networks}'); preserving ${STATE_DIR}" >&2
    exit 1
  fi

  local store_cleaned=1
  if [[ -n "${recorded_store_dir}" && -e "${recorded_store_dir}" ]]; then
    if ! remove_dir_root_safe "${recorded_store_dir}"; then
      echo "ERROR: failed to remove shared store directory '${recorded_store_dir}'; preserving ${STATE_DIR} for retry" >&2
      store_cleaned=0
      rc=1
    fi
  fi

  if [[ "${store_cleaned}" -eq 1 && -e "${STATE_DIR}" ]]; then
    if ! remove_dir_root_safe "${STATE_DIR}"; then
      echo "ERROR: failed to remove state directory '${STATE_DIR}'" >&2
      rc=1
    fi
  fi

  if [[ "${rc}" -ne 0 ]]; then
    exit "${rc}"
  fi
  echo "OK: fullstack-debug teardown complete (project=${PROJECT_NAME})"
}

LOCK_NET="${PROJECT_NAME}__smoke_lock"
SMOKE_OWNED_LOCK_NET=0
SMOKE_OWNED=0
SMOKE_IN_ACQUIRE=0
SMOKE_DEFER_SIGNAL=""
SMOKE_SIGNAL_RC=0
SMOKE_CLEANUP_DONE=0

smoke_on_signal() {
  local sig="$1"
  if [[ "${SMOKE_IN_ACQUIRE}" -eq 1 ]]; then
    SMOKE_DEFER_SIGNAL="${sig}"
    return
  fi
  case "${sig}" in
    INT)  SMOKE_SIGNAL_RC=130 ;;
    TERM) SMOKE_SIGNAL_RC=143 ;;
    *)    SMOKE_SIGNAL_RC=1 ;;
  esac
  exit "${SMOKE_SIGNAL_RC}"
}

smoke_check_deferred_signal() {
  if [[ -n "${SMOKE_DEFER_SIGNAL}" ]]; then
    local sig="${SMOKE_DEFER_SIGNAL}"
    SMOKE_DEFER_SIGNAL=""
    smoke_on_signal "${sig}"
  fi
}

smoke_cleanup() {
  local rc=$?
  if [[ "${SMOKE_CLEANUP_DONE}" -eq 1 ]]; then
    return
  fi
  SMOKE_CLEANUP_DONE=1
  trap - EXIT INT TERM
  set +e

  if [[ "${SMOKE_SIGNAL_RC}" -ne 0 ]]; then
    rc="${SMOKE_SIGNAL_RC}"
  fi

  if [[ "${SMOKE_OWNED}" -eq 1 ]]; then
    if [[ "${rc}" -ne 0 && -f "${RUNTIME_ENV}" ]]; then
      echo "=== fullstack-debug smoke failure diagnostics (project=${PROJECT_NAME}) ===" >&2
      run_compose "${RUNTIME_ENV}" ps -a >&2 || true
      run_compose "${RUNTIME_ENV}" logs --tail=40 mega2 megaui megaui-collab orion-server scorpiofs buck2 orion-worker >&2 || true
    fi
    if ! RUN_ID="${RUN_ID}" bash "${SCRIPT_PATH}" down; then
      echo "ERROR: fullstack-debug smoke teardown failed for RUN_ID=${RUN_ID}" >&2
      rc=1
    fi
  fi

  if [[ "${SMOKE_OWNED_LOCK_NET}" -eq 1 ]]; then
    if ! docker network rm "${LOCK_NET}" >/dev/null 2>&1; then
      echo "ERROR: failed to release smoke lock network '${LOCK_NET}'" >&2
      rc=1
    fi
  fi

  exit "${rc}"
}

probe_host_http_200() {
  local label="$1"
  local url="$2"
  python3 - "${label}" "${url}" <<'PY'
import sys
import urllib.error
import urllib.request

class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None

label = sys.argv[1]
url = sys.argv[2]
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())
req = urllib.request.Request(url, method="GET")
try:
    with opener.open(req, timeout=10) as resp:
        code = resp.status
except urllib.error.HTTPError as err:
    code = err.code
except Exception as err:
    raise SystemExit(f"ERROR: {label} health probe failed for {url}: {err}")

if code != 200:
    raise SystemExit(f"ERROR: {label} health probe {url} returned HTTP {code} (expected 200)")
print(f"[smoke] {label} health probe OK (HTTP 200): {url}")
PY
}

issue_smoke_token() {
  local scope="$1"
  local out_path="$2"
  local jwt_issuer="$3"
  local jwt_audience="$4"
  local jwt_key_id="$5"
  local env_id="$6"
  (umask 077 && : >"${out_path}")
  chmod 600 "${out_path}"
  exec 3>"${out_path}"
  python3 "${ISSUE_TOKEN_SCRIPT}" \
    --secret-file "${SECRET_DIR}/orion_jwt_hmac_secret" \
    --issuer "${jwt_issuer}" \
    --audience "${jwt_audience}" \
    --subject "fullstack-smoke-${RUN_ID}" \
    --environment-id "${env_id}" \
    --scope "${scope}" \
    --ttl-seconds 300 \
    --key-id "${jwt_key_id}" \
    --output-fd 3
  exec 3>&-
}

cmd_smoke() {
  check_dep_02
  if ! command -v git >/dev/null 2>&1; then
    echo "BLOCKED: DEP-02 (required host tool missing: git)" >&2
    exit 2
  fi
  if [[ ! -f "${ISSUE_TOKEN_SCRIPT}" ]]; then
    echo "ERROR: missing token issuer script: ${ISSUE_TOKEN_SCRIPT}" >&2
    exit 1
  fi
  if [[ ! -d "${FIXTURE_DIR}" ]]; then
    echo "ERROR: missing minimal_buck2 fixture directory: ${FIXTURE_DIR}" >&2
    exit 1
  fi

  local store_dir
  if [[ -n "${SCORPIO_HOST_STORE_DIR:-}" ]]; then
    store_dir="${SCORPIO_HOST_STORE_DIR%/}/orion2-${RUN_ID}"
  else
    store_dir="${STATE_DIR}/scorpio-store"
  fi
  check_dep_wk_04 "${store_dir}"
  check_dep_wk_05

  trap 'smoke_on_signal INT' INT
  trap 'smoke_on_signal TERM' TERM
  trap smoke_cleanup EXIT

  # Atomically reserve RUN_ID daemon-wide before checking pre-existing state or arming teardown
  SMOKE_IN_ACQUIRE=1
  if docker network create --driver bridge --internal "${LOCK_NET}" >/dev/null 2>&1; then
    SMOKE_OWNED_LOCK_NET=1
    SMOKE_IN_ACQUIRE=0
    smoke_check_deferred_signal
  else
    SMOKE_IN_ACQUIRE=0
    smoke_check_deferred_signal
    echo "ERROR: RUN_ID '${RUN_ID}' smoke lock '${LOCK_NET}' already exists; concurrent run or stale lock detected" >&2
    exit 1
  fi

  local existing_containers existing_volumes existing_networks
  existing_containers="$(docker ps -aq --filter "label=com.docker.compose.project=${PROJECT_NAME}")"
  existing_volumes="$(docker volume ls -q --filter "label=com.docker.compose.project=${PROJECT_NAME}")"
  existing_networks="$(docker network ls -q --filter "label=com.docker.compose.project=${PROJECT_NAME}")"
  if [[ -n "${existing_containers}" || -n "${existing_volumes}" || -n "${existing_networks}" || -e "${STATE_DIR}" || -e "${store_dir}" ]]; then
    echo "ERROR: RUN_ID '${RUN_ID}' already has existing Docker resources or directories; refusing to clobber" >&2
    exit 1
  fi

  SMOKE_OWNED=1

  ORION_WORKER_WORKSPACE_BACKEND="${SMOKE_BACKEND}" cmd_up

  local megaui_port collab_port orion_port mega2_port scorpio_port
  local jwt_issuer jwt_audience jwt_key_id env_id
  megaui_port="$(sed -n 's/^MEGAUI_HOST_PORT=//p' "${RUNTIME_ENV}" | head -n 1)"
  collab_port="$(sed -n 's/^MEGAUI_COLLAB_HOST_PORT=//p' "${RUNTIME_ENV}" | head -n 1)"
  orion_port="$(sed -n 's/^ORION_SERVER_HOST_PORT=//p' "${RUNTIME_ENV}" | head -n 1)"
  mega2_port="$(sed -n 's/^MEGA2_HOST_PORT=//p' "${RUNTIME_ENV}" | head -n 1)"
  scorpio_port="$(sed -n 's/^SCORPIO_HOST_PORT=//p' "${RUNTIME_ENV}" | head -n 1)"
  jwt_issuer="$(sed -n 's/^ORION_JWT_ISSUER=//p' "${RUNTIME_ENV}" | head -n 1)"
  jwt_audience="$(sed -n 's/^ORION_JWT_AUDIENCE=//p' "${RUNTIME_ENV}" | head -n 1)"
  jwt_key_id="$(sed -n 's/^ORION_JWT_CURRENT_KEY_ID=//p' "${RUNTIME_ENV}" | head -n 1)"
  env_id="$(sed -n 's/^ORION_WORKER_ENVIRONMENT_ID=//p' "${RUNTIME_ENV}" | head -n 1)"

  echo "[smoke] verifying all 6 core service health endpoints (backend=${SMOKE_BACKEND})"
  probe_host_http_200 "mega2" "http://127.0.0.1:${mega2_port}/api/v2/snapshots/capabilities"
  probe_host_http_200 "megaui" "http://127.0.0.1:${megaui_port}/api/health"
  probe_host_http_200 "megaui-collab" "http://127.0.0.1:${collab_port}/health"
  probe_host_http_200 "orion-server" "http://127.0.0.1:${orion_port}/v1/ready"
  probe_host_http_200 "scorpiofs" "http://127.0.0.1:${scorpio_port}/health"

  local buck2_http_code=""
  buck2_http_code="$(run_compose "${RUNTIME_ENV}" exec -T scorpiofs curl -sS -o /dev/null -w '%{http_code}' --max-time 5 http://buck2:2730/health)"
  if [[ "${buck2_http_code}" != "200" ]]; then
    echo "ERROR: buck2 internal health probe http://buck2:2730/health returned HTTP ${buck2_http_code} (expected 200)" >&2
    exit 1
  fi
  echo "[smoke] buck2 internal health probe OK (HTTP 200): http://buck2:2730/health"

  # Push minimal offline Starlark Buck2 fixture to live mega2 /project and capture commit_sha
  local seed_dir="${STATE_DIR}/seed-repo"
  rm -rf -- "${seed_dir}"
  echo "[smoke] seeding live mega2 /project with minimal_buck2 fixture"
  GIT_TERMINAL_PROMPT=0 git clone --quiet "http://127.0.0.1:${mega2_port}/project" "${seed_dir}"
  cp -a "${FIXTURE_DIR}/." "${seed_dir}/"
  git -C "${seed_dir}" add -A
  git -C "${seed_dir}" -c user.name="orion2-smoke" -c user.email="smoke@orion2.local" commit --quiet -m "fullstack smoke minimal_buck2 (${RUN_ID})"
  GIT_TERMINAL_PROMPT=0 git -C "${seed_dir}" -c pack.window=0 push --quiet origin HEAD:refs/heads/main

  local commit_sha=""
  if [[ "${SMOKE_BACKEND}" == "libra" ]]; then
    # libra backend clones http://mega2:8000/project directly, so use the /project subtree commit_sha
    commit_sha="$(GIT_TERMINAL_PROMPT=0 git ls-remote --quiet "http://127.0.0.1:${mega2_port}/project" refs/heads/main | awk 'NR==1 {print $1}')"
  else
    # mega2 MST/2 derives namespace_view_id from the monorepo root '/' main commit
    # that wraps the /project push (while scope="/project" selects the subtree).
    commit_sha="$(GIT_TERMINAL_PROMPT=0 git ls-remote --quiet "http://127.0.0.1:${mega2_port}/" refs/heads/main | awk 'NR==1 {print $1}')"
  fi
  if [[ ! "${commit_sha}" =~ ^[0-9a-f]{40}([0-9a-f]{24})?$ ]]; then
    echo "ERROR: failed to extract valid 40/64-char lowercase hex commit_sha from mega2 (backend=${SMOKE_BACKEND}, got '${commit_sha}')" >&2
    exit 1
  fi
  echo "[smoke] pushed minimal_buck2 to mega2 /project (backend=${SMOKE_BACKEND}, commit_sha=${commit_sha})"

  # Issue short-lived scoped JWTs into 0700/0600 directory via protected fd
  local token_dir="${STATE_DIR}/tokens"
  (umask 077 && mkdir -m 0700 -p -- "${token_dir}")
  chmod 700 "${token_dir}"
  issue_smoke_token "task.write" "${token_dir}/task_write.jwt" "${jwt_issuer}" "${jwt_audience}" "${jwt_key_id}" "${env_id}"
  issue_smoke_token "task.read" "${token_dir}/task_read.jwt" "${jwt_issuer}" "${jwt_audience}" "${jwt_key_id}" "${env_id}"
  issue_smoke_token "log.read" "${token_dir}/log_read.jwt" "${jwt_issuer}" "${jwt_audience}" "${jwt_key_id}" "${env_id}"

  # Wait briefly for orion-worker WS registration
  sleep 2

  echo "[smoke] submitting real //smoke:ok build task (backend=${SMOKE_BACKEND})"
  python3 - "http://127.0.0.1:${orion_port}" "http://127.0.0.1:${scorpio_port}" "${token_dir}" "${env_id}" "/project" "${commit_sha}" "${RUN_ID}" "${SMOKE_BACKEND}" <<'PY'
import json
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

orion_base = sys.argv[1]
scorpio_base = sys.argv[2]
token_dir = Path(sys.argv[3])
env_id = sys.argv[4]
repo_path = sys.argv[5]
commit_sha = sys.argv[6]
run_id = sys.argv[7]
backend = sys.argv[8]

tok_write = (token_dir / "task_write.jwt").read_text(encoding="utf-8").strip()
tok_read = (token_dir / "task_read.jwt").read_text(encoding="utf-8").strip()
tok_log = (token_dir / "log_read.jwt").read_text(encoding="utf-8").strip()


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())


def http_json(base: str, method: str, path: str, token=None, payload=None, extra_headers=None, timeout: int = 15):
    headers = {
        "X-Request-Id": f"req-{run_id}-{int(time.time() * 1000)}",
    }
    if token is not None:
        headers["Authorization"] = f"Bearer {token}"
    data = None
    if payload is not None:
        data = json.dumps(payload).encode("utf-8")
        headers["Content-Type"] = "application/json"
    if extra_headers:
        headers.update(extra_headers)
    req = urllib.request.Request(base + path, data=data, headers=headers, method=method)
    try:
        with opener.open(req, timeout=timeout) as resp:
            raw = resp.read().decode("utf-8")
            return resp.status, json.loads(raw)
    except urllib.error.HTTPError as err:
        body = err.read().decode("utf-8", errors="replace")
        raise SystemExit(f"HTTP {err.code} on {method} {base}{path}: {body}")


status, created = http_json(
    orion_base,
    "POST",
    "/v1/tasks",
    token=tok_write,
    payload={
        "namespace": "orion.v1",
        "version": 1,
        "environment_id": env_id,
        "targets": ["//smoke:ok"],
        "source": {
            "repo_path": repo_path,
            "commit_sha": commit_sha,
            "ref_name": "main",
        },
    },
    extra_headers={"Idempotency-Key": f"idem-{run_id}-fullstack-{backend}-ok"},
)
if status not in (200, 201, 202):
    raise SystemExit(f"unexpected create_task HTTP status: {status}")

task_id = created["task_id"]
attempt_id = created["attempt_id"]
print(f"[smoke] created task_id={task_id} attempt_id={attempt_id}")

deadline = time.monotonic() + 120.0
final_task = None
while time.monotonic() < deadline:
    _, task_state = http_json(orion_base, "GET", f"/v1/tasks/{task_id}", token=tok_read)
    st = task_state.get("status")
    if st in ("succeeded", "failed", "cancelled"):
        final_task = task_state
        break
    time.sleep(0.5)

if final_task is None:
    raise SystemExit(f"timed out waiting for //smoke:ok task {task_id}")
if final_task.get("status") != "succeeded":
    raise SystemExit(f"expected //smoke:ok status=succeeded, got {final_task}")
print(f"[smoke] task {task_id} reached status=succeeded")

# Verify non-empty SSE build log stream
sse_req = urllib.request.Request(
    f"{orion_base}/v1/attempts/{attempt_id}/logs",
    headers={
        "Authorization": f"Bearer {tok_log}",
        "X-Request-Id": f"req-{run_id}-sse",
        "Accept": "text/event-stream",
    },
    method="GET",
)
with opener.open(sse_req, timeout=30) as resp:
    ct = resp.headers.get("Content-Type", "")
    if "text/event-stream" not in ct:
        raise SystemExit(f"expected text/event-stream, got Content-Type={ct!r}")
    body = resp.read().decode("utf-8", errors="replace")

chunk_chars = 0
saw_complete = False
for line in body.splitlines():
    if line.startswith("data:"):
        data_str = line.split(":", 1)[1].strip()
        try:
            ev = json.loads(data_str)
        except json.JSONDecodeError:
            continue
        if isinstance(ev, dict):
            if "data" in ev and isinstance(ev["data"], str) and ev["data"]:
                chunk_chars += len(ev["data"])
            if ev.get("event") == "log_complete" or ("cursor" in ev and "data" not in ev):
                saw_complete = True

if chunk_chars <= 0 or not saw_complete:
    raise SystemExit(
        f"expected non-empty completed SSE log stream for attempt {attempt_id}; "
        f"chunk_chars={chunk_chars}, saw_complete={saw_complete}, body={body[:500]!r}"
    )
print(f"[smoke] SSE log stream verified (chunk_chars={chunk_chars}, complete={saw_complete})")

if backend == "scorpiofs":
    # Verify scorpiofs /v3/workspaces returns empty array [] after task completion
    ws_deadline = time.monotonic() + 15.0
    last_ws = None
    while time.monotonic() < ws_deadline:
        st_code, ws_body = http_json(scorpio_base, "GET", "/v3/workspaces")
        if st_code == 200 and ws_body == []:
            last_ws = ws_body
            break
        last_ws = ws_body
        time.sleep(0.5)

    if last_ws != []:
        raise SystemExit(f"expected scorpiofs GET /v3/workspaces == [], got {last_ws!r}")
    print(f"[smoke] scorpiofs workspace cleanup verified: GET {scorpio_base}/v3/workspaces == []")
PY

  if [[ "${SMOKE_BACKEND}" == "libra" ]]; then
    echo "[smoke] verifying dual-container clean state for libra backend"
    # Poll briefly (up to 15s) for post-Complete Stage 2 cleanup in orion-worker to finish
    local clean_ok=0
    local i
    for i in $(seq 1 30); do
      local buck2_left="" attempts_worker_left="" attempts_buck2_left="" auth_left=""
      buck2_left="$(run_compose "${RUNTIME_ENV}" exec -T buck2 sh -c '
        for e in /var/lib/orion-buck2-state/* /var/lib/orion-buck2-state/.*; do
          b="$(basename -- "$e")"
          case "$b" in .|..|\*|\.\*|.agent_instance.lock|.recovery.lock|.reconcile_owner.json|.inflight_execs) continue ;; esac
          printf "%s\n" "$e"
        done
        if [ -d /var/lib/orion-buck2-state/.inflight_execs ]; then
          for f in /var/lib/orion-buck2-state/.inflight_execs/* /var/lib/orion-buck2-state/.inflight_execs/.*; do
            b="$(basename -- "$f")"
            case "$b" in .|..|\*|\.\*) continue ;; esac
            printf "%s\n" "$f"
          done
        fi
      ')"
      attempts_worker_left="$(run_compose "${RUNTIME_ENV}" exec -T orion-worker sh -c 'ls -A /var/lib/orion-worker/attempts')"
      attempts_buck2_left="$(run_compose "${RUNTIME_ENV}" exec -T buck2 sh -c 'ls -A /var/lib/orion-worker/attempts')"
      auth_left="$(run_compose "${RUNTIME_ENV}" exec -T orion-worker sh -c '
        for e in /var/lib/orion-worker/auth/* /var/lib/orion-worker/auth/.*; do
          b="$(basename -- "$e")"
          case "$b" in .|..|\*|\.\*|.boot_epoch|.boot_epoch.lock|.worker_instance.lock|.worker_recovery.lock) continue ;; esac
          printf "%s\n" "$e"
        done
      ')"
      if [[ -z "${buck2_left}" && -z "${attempts_worker_left}" && -z "${attempts_buck2_left}" && -z "${auth_left}" ]]; then
        clean_ok=1
        break
      fi
      sleep 0.5
    done
    if [[ "${clean_ok}" -ne 1 ]]; then
      echo "ERROR: residual libra backend state detected after build:" >&2
      echo "  buck2 /var/lib/orion-buck2-state: ${buck2_left}" >&2
      echo "  orion-worker /var/lib/orion-worker/attempts: ${attempts_worker_left}" >&2
      echo "  buck2 /var/lib/orion-worker/attempts: ${attempts_buck2_left}" >&2
      echo "  orion-worker /var/lib/orion-worker/auth: ${auth_left}" >&2
      exit 1
    fi
    # Verify private auth directory is NOT mounted inside buck2 container
    if run_compose "${RUNTIME_ENV}" exec -T buck2 test -e /var/lib/orion-worker/auth; then
      echo "ERROR: private /var/lib/orion-worker/auth must not exist inside buck2 container" >&2
      exit 1
    fi
    echo "[smoke] libra dual-container cleanup verified (/var/lib/orion-buck2-state, shared /var/lib/orion-worker/attempts, private /var/lib/orion-worker/auth clean)"
  fi

  echo "OK: fullstack-debug.sh smoke 6-service health and e2e build passed (RUN_ID=${RUN_ID}, backend=${SMOKE_BACKEND})"
}

case "${SUBCMD}" in
  up)    cmd_up ;;
  down)  cmd_down ;;
  smoke) cmd_smoke ;;
esac
