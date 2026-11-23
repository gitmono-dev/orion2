#!/usr/bin/env bash
set -euo pipefail

export PYTHONDONTWRITEBYTECODE=1

SCRIPT_PATH="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)/$(basename -- "${BASH_SOURCE[0]}")"
SCRIPT_DIR="$(dirname -- "${SCRIPT_PATH}")"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"
COMPOSE_FILE="${REPO_ROOT}/deploy/compose.worker.yaml"
ISSUE_TOKEN_SCRIPT="${REPO_ROOT}/scripts/deploy/issue-token.py"

usage() {
  cat >&2 <<'EOF'
Usage:
  RUN_ID=<id> bash scripts/deploy/worker-compose-smoke.sh [--test-worker-recovery]
EOF
}

TEST_WORKER_RECOVERY=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    -h|--help)
      usage
      exit 0
      ;;
    --test-worker-recovery)
      TEST_WORKER_RECOVERY=1
      shift
      ;;
    *)
      echo "ERROR: unknown argument: $1" >&2
      usage
      exit 2
      ;;
  esac
done

# 1. Validate RUN_ID before touching anything
if [[ -z "${RUN_ID:-}" ]]; then
  echo "ERROR: RUN_ID is required (format: ^[a-z0-9][a-z0-9-]{0,48}$)" >&2
  exit 1
fi
if [[ ! "${RUN_ID}" =~ ^[a-z0-9][a-z0-9-]{0,48}$ ]]; then
  echo "ERROR: invalid RUN_ID '${RUN_ID}' (must match ^[a-z0-9][a-z0-9-]{0,48}$)" >&2
  exit 1
fi

# 2. Pre-flight DEP-02 (Docker Engine + docker compose v2)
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
  if ! command -v "$cmd" >/dev/null 2>&1; then
    echo "BLOCKED: DEP-02 (required host tool missing: ${cmd})" >&2
    exit 2
  fi
done

# 3. Pre-flight DEP-WK-04 (/dev/fuse, sibling repos, shared mount propagation, non-docker-volumes path)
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

PROJECT_NAME="orion2-${RUN_ID}"
LOCK_NET="${PROJECT_NAME}__smoke_lock"
SMOKE_DIR="${REPO_ROOT}/.tmp/test-infra/worker-smoke/${RUN_ID}"
SECRET_DIR="${SMOKE_DIR}/secrets"
TOKEN_DIR="${SMOKE_DIR}/tokens"
RUNTIME_ENV="${SMOKE_DIR}/runtime.env"
CLEANUP_HELPER_IMAGE="postgres:15-alpine@sha256:fe0737ba566a2c5b2a28f34433c0a423261900ec17b9bf7ad115e1aae7e57f1b"

if [[ -n "${SCORPIO_HOST_STORE_DIR:-}" ]]; then
  STORE_DIR="${SCORPIO_HOST_STORE_DIR%/}/orion2-${RUN_ID}"
else
  STORE_DIR="${SMOKE_DIR}/scorpio-store"
fi

# Check parent mount propagation & canonical path before creating stack
CHECK_PARENT="${STORE_DIR}"
while [[ ! -e "${CHECK_PARENT}" ]]; do
  NEXT_PARENT="$(dirname -- "${CHECK_PARENT}")"
  if [[ "${NEXT_PARENT}" == "${CHECK_PARENT}" ]]; then
    break
  fi
  CHECK_PARENT="${NEXT_PARENT}"
done
CANON_PARENT="$(realpath -m -- "${STORE_DIR}")"
if [[ "${CANON_PARENT}" == "/var/lib/docker/volumes" || "${CANON_PARENT}" == /var/lib/docker/volumes/* ]]; then
  echo "BLOCKED: DEP-WK-04 (SCORPIO_HOST_STORE_DIR must not reside under /var/lib/docker/volumes: ${CANON_PARENT})" >&2
  exit 2
fi
PROPAGATION="$(findmnt -no PROPAGATION -T "${CHECK_PARENT}" 2>/dev/null || true)"
if [[ ! ",${PROPAGATION}," =~ (^|[,[:space:]])shared([,[:space:]]|$) ]]; then
  echo "BLOCKED: DEP-WK-04 (parent mount of ${STORE_DIR} does not have shared propagation; got '${PROPAGATION}')" >&2
  exit 2
fi

OWNED_LOCK_NET=0
OWNED_SMOKE_DIR=0
OWNED_STORE_DIR=0
OWNED_STACK=0
IN_ACQUIRE=0
DEFER_SIGNAL=""
SIGNAL_EXIT_CODE=0
CLEANUP_DONE=0
SAMPLER_PID=""

compose() {
  docker compose -p "${PROJECT_NAME}" --env-file "${RUNTIME_ENV}" -f "${COMPOSE_FILE}" "$@"
}

on_signal() {
  local sig="$1"
  if [[ "${IN_ACQUIRE}" -eq 1 ]]; then
    DEFER_SIGNAL="${sig}"
    return
  fi
  case "${sig}" in
    INT)  SIGNAL_EXIT_CODE=130 ;;
    TERM) SIGNAL_EXIT_CODE=143 ;;
    *)    SIGNAL_EXIT_CODE=1 ;;
  esac
  exit "${SIGNAL_EXIT_CODE}"
}

check_deferred_signal() {
  if [[ -n "${DEFER_SIGNAL}" ]]; then
    local sig="${DEFER_SIGNAL}"
    DEFER_SIGNAL=""
    on_signal "${sig}"
  fi
}

cleanup() {
  local rc=$?
  if [[ "${CLEANUP_DONE}" -eq 1 ]]; then
    return
  fi
  CLEANUP_DONE=1
  trap - EXIT INT TERM
  set +e

  if [[ "${SIGNAL_EXIT_CODE}" -ne 0 ]]; then
    rc="${SIGNAL_EXIT_CODE}"
  fi

  if [[ -n "${SAMPLER_PID}" ]]; then
    kill "${SAMPLER_PID}" >/dev/null 2>&1 || true
    wait "${SAMPLER_PID}" >/dev/null 2>&1 || true
    SAMPLER_PID=""
  fi

  local safe_to_remove_dirs=1

  if [[ "${OWNED_STACK}" -eq 1 && -f "${RUNTIME_ENV}" ]]; then
    if [[ "${rc}" -ne 0 ]]; then
      echo "=== worker-compose-smoke failure diagnostics (project=${PROJECT_NAME}) ===" >&2
      compose ps -a >&2 || true
      echo "--- buck2 /health ---" >&2
      compose exec -T buck2 curl -sS -i http://127.0.0.1:2730/health >&2 || true
      echo "" >&2
      echo "--- scorpiofs /v3/workspaces ---" >&2
      compose exec -T buck2 curl -sS -i http://scorpiofs:2725/v3/workspaces >&2 || true
      echo "" >&2
      echo "--- worker dirty marker ---" >&2
      compose exec -T orion-worker sh -c 'ls -la /var/lib/orion-worker/auth; cat /var/lib/orion-worker/auth/.worker_dirty_workspaces.json 2>/dev/null || true' >&2 || true
      compose logs --tail=60 rustfs-init orion-server mst2-fixture scorpiofs buck2 orion-worker >&2 || true
    fi

    docker rm -f "${PROJECT_NAME}-wk37-worker" "${PROJECT_NAME}-wk37-proxy" >/dev/null 2>&1 || true

    compose down -v --remove-orphans >&2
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

    if [[ "${c_rc}" -ne 0 || "${v_rc}" -ne 0 || "${n_rc}" -ne 0 ]]; then
      echo "ERROR: failed to verify Docker resource cleanup for ${PROJECT_NAME} (ps_rc=${c_rc} vol_rc=${v_rc} net_rc=${n_rc}); preserving runtime directories" >&2
      safe_to_remove_dirs=0
      rc=1
    elif [[ -n "${rem_containers}" || -n "${rem_volumes}" || -n "${rem_networks}" ]]; then
      echo "ERROR: residual Docker resources remain for ${PROJECT_NAME} (containers='${rem_containers}' volumes='${rem_volumes}' networks='${rem_networks}'); preserving runtime directories" >&2
      safe_to_remove_dirs=0
      rc=1
    fi
  fi

  if [[ "${safe_to_remove_dirs}" -eq 1 ]]; then
    if [[ "${OWNED_STORE_DIR}" -eq 1 && -e "${STORE_DIR}" ]]; then
      rm -rf -- "${STORE_DIR}" 2>/dev/null || true
      if [[ -e "${STORE_DIR}" && "${OWNED_STACK}" -eq 1 ]]; then
        local canon_store=""
        canon_store="$(realpath -- "${STORE_DIR}" 2>/dev/null || true)"
        if [[ -n "${canon_store}" ]]; then
          docker run --rm --network none --user 0:0 \
            -v "${canon_store}:/cleanup-store" \
            --entrypoint /bin/sh \
            "${CLEANUP_HELPER_IMAGE}" \
            -c 'rm -rf /cleanup-store/* /cleanup-store/.[!.]* /cleanup-store/..?*' >/dev/null 2>&1 || true
        fi
        rm -rf -- "${STORE_DIR}" || true
      fi
      if [[ -e "${STORE_DIR}" ]]; then
        echo "ERROR: failed to remove owned store directory (${STORE_DIR})" >&2
        rc=1
      fi
    fi

    if [[ "${OWNED_SMOKE_DIR}" -eq 1 && -e "${SMOKE_DIR}" ]]; then
      rm -rf -- "${SMOKE_DIR}" || true
      if [[ -e "${SMOKE_DIR}" ]]; then
        echo "ERROR: failed to remove owned smoke directory (${SMOKE_DIR})" >&2
        rc=1
      fi
    fi
  fi

  if [[ "${OWNED_LOCK_NET}" -eq 1 ]]; then
    if ! docker network rm "${LOCK_NET}" >/dev/null 2>&1; then
      echo "ERROR: failed to release daemon project lock network '${LOCK_NET}'" >&2
      rc=1
    fi
  fi

  exit "${rc}"
}
trap 'on_signal INT' INT
trap 'on_signal TERM' TERM
trap cleanup EXIT

# 4. Atomically reserve Compose project daemon-wide, then acquire exclusive workspace & store directories
IN_ACQUIRE=1
if docker network create --driver bridge --internal "${LOCK_NET}" >/dev/null 2>&1; then
  OWNED_LOCK_NET=1
  IN_ACQUIRE=0
  check_deferred_signal
else
  IN_ACQUIRE=0
  check_deferred_signal
  echo "ERROR: Compose project '${PROJECT_NAME}' is already reserved on this Docker daemon (lock '${LOCK_NET}'); refusing to clobber RUN_ID '${RUN_ID}'" >&2
  exit 1
fi

EXISTING_CONTAINERS="$(docker ps -aq --filter "label=com.docker.compose.project=${PROJECT_NAME}")"
EXISTING_VOLUMES="$(docker volume ls -q --filter "label=com.docker.compose.project=${PROJECT_NAME}")"
EXISTING_NETWORKS="$(docker network ls -q --filter "label=com.docker.compose.project=${PROJECT_NAME}")"
if [[ -n "${EXISTING_CONTAINERS}" || -n "${EXISTING_VOLUMES}" || -n "${EXISTING_NETWORKS}" ]]; then
  echo "ERROR: Compose project '${PROJECT_NAME}' already has existing Docker resources; refusing to clobber RUN_ID '${RUN_ID}'" >&2
  exit 1
fi

SMOKE_PARENT="$(dirname -- "${SMOKE_DIR}")"
mkdir -p -- "${SMOKE_PARENT}"
IN_ACQUIRE=1
if (umask 077 && mkdir -m 0700 -- "${SMOKE_DIR}"); then
  OWNED_SMOKE_DIR=1
  IN_ACQUIRE=0
  check_deferred_signal
else
  IN_ACQUIRE=0
  check_deferred_signal
  echo "ERROR: smoke workspace '${SMOKE_DIR}' already exists or cannot be created exclusively; refusing to clobber RUN_ID '${RUN_ID}'" >&2
  exit 1
fi

(umask 077 && mkdir -m 0700 -- "${SECRET_DIR}" "${TOKEN_DIR}")
chmod 700 "${SMOKE_DIR}" "${SECRET_DIR}" "${TOKEN_DIR}"

STORE_PARENT="$(dirname -- "${STORE_DIR}")"
mkdir -p -- "${STORE_PARENT}"
IN_ACQUIRE=1
if mkdir -m 0755 -- "${STORE_DIR}"; then
  OWNED_STORE_DIR=1
  IN_ACQUIRE=0
  check_deferred_signal
else
  IN_ACQUIRE=0
  check_deferred_signal
  echo "ERROR: store directory '${STORE_DIR}' already exists or cannot be created exclusively; refusing to clobber RUN_ID '${RUN_ID}'" >&2
  exit 1
fi
chmod 755 "${STORE_DIR}"

HOST_PORT="${ORION_SERVER_HOST_PORT:-}"
if [[ -z "${HOST_PORT}" ]]; then
  HOST_PORT="$(python3 - <<'PY'
import socket
with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
    s.bind(("127.0.0.1", 0))
    print(s.getsockname()[1])
PY
)"
fi

FIXTURE_COMMIT_SHA="0123456789abcdef0123456789abcdef01234567"
FIXTURE_SCOPE="/project"
ENVIRONMENT_ID="env-compose-1"
JWT_ISSUER="https://orion2.internal/issuer"
JWT_AUDIENCE="orion.v1.server"
JWT_KEY_ID="orion2-current"

python3 - "${SECRET_DIR}" "${RUNTIME_ENV}" "${STORE_DIR}" "${HOST_PORT}" "${RUN_ID}" "${FIXTURE_COMMIT_SHA}" "${FIXTURE_SCOPE}" "${ENVIRONMENT_ID}" "${JWT_ISSUER}" "${JWT_AUDIENCE}" "${JWT_KEY_ID}" <<'PY'
import os
import secrets
import sys
from pathlib import Path

secret_dir = Path(sys.argv[1])
runtime_env = Path(sys.argv[2])
store_dir = Path(sys.argv[3]).resolve()
host_port = sys.argv[4]
run_id = sys.argv[5]
commit_sha = sys.argv[6]
scope = sys.argv[7]
env_id = sys.argv[8]
issuer = sys.argv[9]
audience = sys.argv[10]
key_id = sys.argv[11]

pg_pass = secrets.token_hex(24)
s3_admin_ak = "admin" + secrets.token_hex(8)
s3_admin_sk = secrets.token_hex(24)
s3_srv_ak = "srv" + secrets.token_hex(8)
s3_srv_sk = secrets.token_hex(24)
jwt_secret = secrets.token_hex(32)


def write_secret(path: Path, value: str) -> None:
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as f:
        f.write(value + "\n")
    os.chmod(path, 0o600)


write_secret(secret_dir / "orion_database_url", f"postgres://orion2:{pg_pass}@postgres:5432/orion2")
write_secret(secret_dir / "orion_jwt_hmac_secret", jwt_secret)
write_secret(secret_dir / "orion_s3_admin_access_key", s3_admin_ak)
write_secret(secret_dir / "orion_s3_admin_secret_key", s3_admin_sk)
write_secret(secret_dir / "orion_s3_access_key_id", s3_srv_ak)
write_secret(secret_dir / "orion_s3_secret_access_key", s3_srv_sk)

env_lines = [
    f"ORION_TEST_PG_USER=orion2",
    f"ORION_TEST_PG_DB=orion2",
    f"ORION_TEST_PG_PASSWORD={pg_pass}",
    f"ORION_TEST_S3_ACCESS_KEY_ID={s3_admin_ak}",
    f"ORION_TEST_S3_SECRET_ACCESS_KEY={s3_admin_sk}",
    f"ORION_S3_BUCKET=orion2",
    f"ORION_SECRET_DIR={secret_dir.resolve()}",
    f"SCORPIO_HOST_STORE_DIR={store_dir}",
    f"ORION_SERVER_HOST_PORT={host_port}",
    f"ORION_LOCK_KEY=orion2-{run_id}",
    f"ORION_JWT_ISSUER={issuer}",
    f"ORION_JWT_AUDIENCE={audience}",
    f"ORION_JWT_CURRENT_KEY_ID={key_id}",
    f"ORION_WORKER_ID=worker-{run_id}",
    f"ORION_WORKER_ENVIRONMENT_ID={env_id}",
    f"ORION_WORKER_HOSTNAME=orion-worker",
    f"ORION_MST2_FIXTURE_COMMIT_SHA={commit_sha}",
    f"ORION_MST2_FIXTURE_SCOPE={scope}",
]
fd = os.open(runtime_env, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
with os.fdopen(fd, "w", encoding="utf-8") as f:
    f.write("\n".join(env_lines) + "\n")
os.chmod(runtime_env, 0o600)
PY

# Issue scoped JWTs into 0600 files via protected fd
issue_scoped_token() {
  local scope="$1"
  local out_path="$2"
  (umask 077 && : >"${out_path}")
  chmod 600 "${out_path}"
  exec 3>"${out_path}"
  python3 "${ISSUE_TOKEN_SCRIPT}" \
    --secret-file "${SECRET_DIR}/orion_jwt_hmac_secret" \
    --issuer "${JWT_ISSUER}" \
    --audience "${JWT_AUDIENCE}" \
    --subject "smoke-caller-${RUN_ID}" \
    --environment-id "${ENVIRONMENT_ID}" \
    --scope "${scope}" \
    --ttl-seconds 300 \
    --key-id "${JWT_KEY_ID}" \
    --output-fd 3
  exec 3>&-
}

issue_scoped_token "task.write" "${TOKEN_DIR}/task_write.jwt"
issue_scoped_token "task.read" "${TOKEN_DIR}/task_read.jwt"
issue_scoped_token "log.read" "${TOKEN_DIR}/log_read.jwt"

# 5. Launch static Compose stack in one shot
echo "[smoke] starting isolated Compose stack project=${PROJECT_NAME} port=127.0.0.1:${HOST_PORT}"
OWNED_STACK=1
compose up -d --build --wait

# 6. Validate scorpio config inside the built scorpiofs container
echo "[smoke] validating scorpio config inside built scorpiofs container"
compose exec -T scorpiofs scorpio --config-path /etc/scorpiofs/scorpio.toml config validate
compose exec -T scorpiofs sh -c 'tmp="$(mktemp)"; trap "rm -f -- \"$tmp\"" EXIT; cat >"$tmp"; scorpio --config-path "$tmp" config validate' <"${REPO_ROOT}/deploy/worker-scorpio.toml.example"

# Wait briefly for orion-worker to complete registration against orion-server
sleep 2

# 7. Start background rslave FUSE mount visibility sampler in buck2 container while //smoke:ok runs
FUSE_SEEN_FILE="${SMOKE_DIR}/fuse_seen.txt"
: >"${FUSE_SEEN_FILE}"
(
  while true; do
    if mount_line="$(compose exec -T buck2 awk '$5 ~ /^\/var\/lib\/scorpiofs\/store\/workspaces-v3\// && $9 ~ /fuse/ {print $5, $9}' /proc/self/mountinfo 2>/dev/null)" && [[ -n "${mount_line}" ]]; then
      printf '%s\n' "${mount_line}" >"${FUSE_SEEN_FILE}"
      break
    fi
    sleep 0.1
  done
) &
SAMPLER_PID=$!

# 8. Submit //smoke:ok, poll to succeeded, check targets API, and verify non-empty SSE log stream
echo "[smoke] submitting //smoke:ok build task"
python3 - "http://127.0.0.1:${HOST_PORT}" "${TOKEN_DIR}" "${ENVIRONMENT_ID}" "${FIXTURE_SCOPE}" "${FIXTURE_COMMIT_SHA}" "${RUN_ID}" <<'PY'
import json
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

base_url = sys.argv[1]
token_dir = Path(sys.argv[2])
env_id = sys.argv[3]
repo_path = sys.argv[4]
commit_sha = sys.argv[5]
run_id = sys.argv[6]

tok_write = (token_dir / "task_write.jwt").read_text(encoding="utf-8").strip()
tok_read = (token_dir / "task_read.jwt").read_text(encoding="utf-8").strip()
tok_log = (token_dir / "log_read.jwt").read_text(encoding="utf-8").strip()


def http_json(method: str, path: str, token: str, payload=None, extra_headers=None):
    headers = {
        "Authorization": f"Bearer {token}",
        "X-Request-Id": f"req-{run_id}-{int(time.time() * 1000)}",
    }
    data = None
    if payload is not None:
        data = json.dumps(payload).encode("utf-8")
        headers["Content-Type"] = "application/json"
    if extra_headers:
        headers.update(extra_headers)
    req = urllib.request.Request(base_url + path, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=15) as resp:
            return resp.status, json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as err:
        body = err.read().decode("utf-8", errors="replace")
        raise SystemExit(f"HTTP {err.code} on {method} {path}: {body}")


# Create //smoke:ok task
status, created = http_json(
    "POST",
    "/v1/tasks",
    tok_write,
    payload={
        "namespace": "orion.v1",
        "version": 1,
        "environment_id": env_id,
        "targets": ["//smoke:ok"],
        "source": {
            "repo_path": repo_path,
            "commit_sha": commit_sha,
        },
    },
    extra_headers={"Idempotency-Key": f"idem-{run_id}-ok"},
)
if status not in (200, 201, 202):
    raise SystemExit(f"unexpected create_task HTTP status: {status}")
task_id = created["task_id"]
attempt_id = created["attempt_id"]
print(f"[smoke] created task_id={task_id} attempt_id={attempt_id}")

# Poll until terminal
deadline = time.monotonic() + 120.0
final_task = None
while time.monotonic() < deadline:
    _, task_state = http_json("GET", f"/v1/tasks/{task_id}", tok_read)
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

# Check targets API
_, targets_resp = http_json("GET", f"/v1/attempts/{attempt_id}/targets", tok_read)
items = targets_resp.get("items") or []
has_success = any(
    item.get("status") == "success"
    and (
        item.get("target_path") == "//smoke:ok"
        or (item.get("target_package") == "smoke" and item.get("target_name") == "ok")
    )
    for item in items
)
if not has_success:
    raise SystemExit(f"expected //smoke:ok targets API to contain status=success, got: {targets_resp}")
print(f"[smoke] targets API verified ({len(items)} item(s), //smoke:ok status=success)")

# Check SSE log stream returns non-empty output
sse_req = urllib.request.Request(
    f"{base_url}/v1/attempts/{attempt_id}/logs",
    headers={
        "Authorization": f"Bearer {tok_log}",
        "X-Request-Id": f"req-{run_id}-sse",
        "Accept": "text/event-stream",
    },
    method="GET",
)
with urllib.request.urlopen(sse_req, timeout=30) as resp:
    ct = resp.headers.get("Content-Type", "")
    if "text/event-stream" not in ct:
        raise SystemExit(f"expected text/event-stream, got Content-Type={ct!r}")
    body = resp.read().decode("utf-8", errors="replace")

chunk_bytes = 0
saw_complete = False
for line in body.splitlines():
    if line.startswith("data: "):
        try:
            ev = json.loads(line[6:])
        except json.JSONDecodeError:
            continue
        if "data" in ev and isinstance(ev["data"], str) and ev["data"]:
            chunk_bytes += len(ev["data"])
        if ev.get("event") == "log_complete" or ("cursor" in ev and "data" not in ev):
            saw_complete = True

if chunk_bytes == 0 or not saw_complete:
    raise SystemExit(
        f"expected non-empty completed SSE log output for //smoke:ok (chunk_bytes={chunk_bytes}, saw_complete={saw_complete}), body={body[:500]!r}"
    )
print(f"[smoke] SSE log stream verified ({chunk_bytes} chars, complete={saw_complete})")
PY

# 9. Verify rslave FUSE visibility inside buck2 container
kill "${SAMPLER_PID}" >/dev/null 2>&1 || true
wait "${SAMPLER_PID}" >/dev/null 2>&1 || true
SAMPLER_PID=""

if [[ ! -s "${FUSE_SEEN_FILE}" ]]; then
  echo "ERROR: buck2 container did not observe a scorpiofs FUSE mount under /var/lib/scorpiofs/store/workspaces-v3/ via rslave during //smoke:ok build" >&2
  exit 1
fi
echo "[smoke] buck2 rslave FUSE visibility verified: $(cat "${FUSE_SEEN_FILE}")"

# 10. Negative paths (WK-30): //smoke:fail (failed + SSE diagnostics) and unknown commit_sha (500 SNAPSHOT_ERROR fail-closed)
UNKNOWN_COMMIT_SHA="ffffffffffffffffffffffffffffffffffffffff"
echo "[smoke] submitting negative-path tasks (//smoke:fail and unknown commit_sha)"
python3 - "http://127.0.0.1:${HOST_PORT}" "${TOKEN_DIR}" "${ENVIRONMENT_ID}" "${FIXTURE_SCOPE}" "${FIXTURE_COMMIT_SHA}" "${UNKNOWN_COMMIT_SHA}" "${RUN_ID}" <<'PY'
import json
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

base_url = sys.argv[1]
token_dir = Path(sys.argv[2])
env_id = sys.argv[3]
repo_path = sys.argv[4]
known_sha = sys.argv[5]
unknown_sha = sys.argv[6]
run_id = sys.argv[7]

tok_write = (token_dir / "task_write.jwt").read_text(encoding="utf-8").strip()
tok_read = (token_dir / "task_read.jwt").read_text(encoding="utf-8").strip()
tok_log = (token_dir / "log_read.jwt").read_text(encoding="utf-8").strip()


def http_json(method: str, path: str, token: str, payload=None, extra_headers=None):
    headers = {
        "Authorization": f"Bearer {token}",
        "X-Request-Id": f"req-{run_id}-{int(time.time() * 1000)}",
    }
    data = None
    if payload is not None:
        data = json.dumps(payload).encode("utf-8")
        headers["Content-Type"] = "application/json"
    if extra_headers:
        headers.update(extra_headers)
    req = urllib.request.Request(base_url + path, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=15) as resp:
            return resp.status, json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as err:
        body = err.read().decode("utf-8", errors="replace")
        raise SystemExit(f"HTTP {err.code} on {method} {path}: {body}")


def submit_and_wait(label: str, targets, commit_sha: str, idem_suffix: str):
    status, created = http_json(
        "POST",
        "/v1/tasks",
        tok_write,
        payload={
            "namespace": "orion.v1",
            "version": 1,
            "environment_id": env_id,
            "targets": targets,
            "source": {
                "repo_path": repo_path,
                "commit_sha": commit_sha,
            },
        },
        extra_headers={"Idempotency-Key": f"idem-{run_id}-{idem_suffix}"},
    )
    if status not in (200, 201, 202):
        raise SystemExit(f"unexpected create_task HTTP status for {label}: {status}")
    task_id = created["task_id"]
    attempt_id = created["attempt_id"]
    print(f"[smoke] created {label} task_id={task_id} attempt_id={attempt_id}")

    deadline = time.monotonic() + 45.0
    final_task = None
    last_task = None
    while time.monotonic() < deadline:
        _, task_state = http_json("GET", f"/v1/tasks/{task_id}", tok_read)
        last_task = task_state
        st = task_state.get("status")
        if st in ("succeeded", "failed", "cancelled"):
            final_task = task_state
            break
        time.sleep(0.5)
    if final_task is None:
        raise SystemExit(f"timed out waiting for {label} task {task_id} (last_state={last_task})")
    return task_id, attempt_id, final_task


def read_sse_logs(attempt_id: str, req_suffix: str):
    sse_req = urllib.request.Request(
        f"{base_url}/v1/attempts/{attempt_id}/logs",
        headers={
            "Authorization": f"Bearer {tok_log}",
            "X-Request-Id": f"req-{run_id}-{req_suffix}",
            "Accept": "text/event-stream",
        },
        method="GET",
    )
    with urllib.request.urlopen(sse_req, timeout=30) as resp:
        ct = resp.headers.get("Content-Type", "")
        if "text/event-stream" not in ct:
            raise SystemExit(f"expected text/event-stream, got Content-Type={ct!r}")
        body = resp.read().decode("utf-8", errors="replace")

    chunks = []
    saw_complete = False
    for line in body.splitlines():
        if line.startswith("data: "):
            try:
                ev = json.loads(line[6:])
            except json.JSONDecodeError:
                continue
            if "data" in ev and isinstance(ev["data"], str) and ev["data"]:
                chunks.append(ev["data"])
            if ev.get("event") == "log_complete" or ("cursor" in ev and "data" not in ev):
                saw_complete = True
    return "".join(chunks), saw_complete, body


# 10a. //smoke:fail must reach status=failed with non-empty SSE diagnostics
fail_tid, fail_aid, fail_task = submit_and_wait("//smoke:fail", ["//smoke:fail"], known_sha, "fail")
if fail_task.get("status") != "failed":
    raise SystemExit(f"expected //smoke:fail status=failed, got {fail_task}")
print(f"[smoke] //smoke:fail task {fail_tid} reached status=failed")

fail_text, fail_complete, fail_raw = read_sse_logs(fail_aid, "sse-fail")
if not fail_text or not fail_complete:
    raise SystemExit(
        f"expected non-empty completed SSE log for //smoke:fail (len={len(fail_text)}, complete={fail_complete}), raw={fail_raw[:500]!r}"
    )
if "orion2 buck2 smoke intentional failure" not in fail_text:
    raise SystemExit(
        f"expected //smoke:fail diagnostic text in SSE logs, got: {fail_text[:500]!r}"
    )
print(f"[smoke] //smoke:fail SSE diagnostics verified ({len(fail_text)} chars, complete={fail_complete})")

# 10b. Unknown commit_sha must fail-closed with live scorpiofs 500 SNAPSHOT_ERROR (never fall back to latest)
unk_tid, unk_aid, unk_task = submit_and_wait("unknown-commit", ["//smoke:ok"], unknown_sha, "unknown-sha")
if unk_task.get("status") != "failed":
    raise SystemExit(f"expected unknown commit_sha task to fail-closed with status=failed, got {unk_task}")
print(f"[smoke] unknown commit_sha task {unk_tid} failed-closed with status=failed")

unk_text, unk_complete, unk_raw = read_sse_logs(unk_aid, "sse-unknown-sha")
if not unk_text or not unk_complete:
    raise SystemExit(
        f"expected completed SSE diagnostic log for unknown commit_sha attempt {unk_aid} (len={len(unk_text)}, complete={unk_complete}), raw={unk_raw[:500]!r}"
    )
import re
m = re.search(
    r'scorpiofs create failed \(HTTP 500, code=Some\("SNAPSHOT_ERROR"\)\): workspace ([0-9a-f-]+):',
    unk_text,
)
if not m:
    raise SystemExit(
        f"expected correlated HTTP 500 SNAPSHOT_ERROR with failed workspace id in attempt {unk_aid} SSE log, got: {unk_text[:600]!r}"
    )
failed_ws_id = m.group(1)
print(
    f"[smoke] verified attempt {unk_aid} SSE diagnostic recorded live scorpiofs HTTP 500 SNAPSHOT_ERROR (failed workspace_id={failed_ws_id})"
)
PY

# 11. Verify orion-worker immediately cleaned the MountState::Failed entry
WORKSPACES_JSON="$(compose exec -T buck2 curl -fsS http://scorpiofs:2725/v3/workspaces)"
python3 - "${WORKSPACES_JSON}" <<'PY'
import json
import sys

raw = sys.argv[1]
data = json.loads(raw)
if data != []:
    raise SystemExit(f"expected GET /v3/workspaces == [] after unknown commit_sha cleanup, got: {data!r}")
print("[smoke] verified GET /v3/workspaces == [] (MountState::Failed cleaned)")
PY

# Helper: wait (up to 15s) for post-task triple empty-state verification (WK-24)
verify_triple_empty_state() {
  local label="$1"
  local attempt=0
  local max_attempts=75
  while true; do
    attempt=$((attempt + 1))
    local ws_json="" ws_dir_entries="" buck2_check=""
    ws_json="$(compose exec -T buck2 curl -fsS http://scorpiofs:2725/v3/workspaces 2>/dev/null || echo "__ERR__")"
    ws_dir_entries="$(compose exec -T buck2 sh -c 'if [ -d /var/lib/scorpiofs/store/workspaces-v3 ]; then ls -A /var/lib/scorpiofs/store/workspaces-v3; fi' 2>/dev/null || echo "__ERR__")"
    buck2_check="$(compose exec -T buck2 sh -c '
      set -eu
      root=/var/lib/orion-buck2-state
      if [ ! -d "$root" ]; then
        echo "OK"
        exit 0
      fi
      bad=""
      for entry in "$root"/* "$root"/.[!.]* "$root"/..?*; do
        [ -e "$entry" ] || continue
        name="$(basename -- "$entry")"
        case "$name" in
          .agent_instance.lock|.recovery.lock|.reconcile_owner.json)
            ;;
          .inflight_execs)
            if [ -n "$(ls -A "$entry" 2>/dev/null)" ]; then
              bad="${bad} .inflight_execs:$(ls -A "$entry" | tr "\n" ",")"
            fi
            ;;
          *)
            bad="${bad} ${name}"
            ;;
        esac
      done
      if [ -n "$bad" ]; then
        printf "LEFTOVER:%s\n" "$bad"
      else
        echo "OK"
      fi
    ' 2>/dev/null || echo "__ERR__")"

    if [[ "${ws_json}" == "[]" && -z "${ws_dir_entries}" && "${buck2_check}" == "OK" ]]; then
      echo "[smoke] triple empty-state verified (${label}): /v3/workspaces=[], workspaces-v3 empty, /var/lib/orion-buck2-state clean"
      return 0
    fi

    if [[ "${attempt}" -ge "${max_attempts}" ]]; then
      echo "ERROR: triple empty-state check failed (${label}): workspaces_api='${ws_json}' workspaces_v3='${ws_dir_entries}' buck2_state='${buck2_check}'" >&2
      return 1
    fi
    sleep 0.2
  done
}

# 12. CoW isolation across two consecutive builds (WK-24):
#     Build 1 writes a probe file into its CoW workspace and runs real buck2 //smoke:ok;
#     Build 2 mounts a fresh CoW workspace for the same view_id and verifies zero residue.
echo "[smoke] verifying CoW isolation across two consecutive builds (WK-24)"
COW_VIEW_ID="$(python3 - "${FIXTURE_COMMIT_SHA}" <<'PY'
import hashlib
import sys
commit_sha = sys.argv[1].encode("utf-8")
digest = hashlib.sha256(b"mega.mst2.namespaceview\0" + commit_sha).hexdigest()
print(f"sha256:{digest}")
PY
)"

compose exec -T buck2 sh -eu -c '
  view_id="$1"
  scope="$2"
  run_id="$3"
  probe_name=".wk24-cow-isolation-probe-${run_id}"
  state_root="/var/lib/orion-buck2-state"
  ws1_id=""
  ws2_id=""
  cleanup_cow() {
    set +e
    if [ -n "$ws1_id" ]; then
      rm -rf "/var/lib/scorpiofs/store/workspaces-v3/${ws1_id}/mount/buck-out/wk24-cow-1" 2>/dev/null || true
      curl -fsS -X POST -H "Content-Type: application/json" -d "{\"discard_dirty\":true}" "http://scorpiofs:2725/v3/workspaces/${ws1_id}/destroy" >/dev/null 2>&1 || true
    fi
    if [ -n "$ws2_id" ]; then
      rm -rf "/var/lib/scorpiofs/store/workspaces-v3/${ws2_id}/mount/buck-out/wk24-cow-2" 2>/dev/null || true
      curl -fsS -X POST -H "Content-Type: application/json" -d "{\"discard_dirty\":true}" "http://scorpiofs:2725/v3/workspaces/${ws2_id}/destroy" >/dev/null 2>&1 || true
    fi
    rm -rf "${state_root}/wk24-cow-1" "${state_root}/wk24-cow-2" 2>/dev/null || true
  }
  trap cleanup_cow EXIT

  req_body="{\"target\":{\"kind\":\"view\",\"view_id\":\"${view_id}\"},\"scope\":\"${scope}\",\"delivery\":\"full\",\"upper_policy\":\"private\"}"

  # Consecutive Build 1: mount, write temp probe file inside workspace, run buck2 //smoke:ok, destroy
  ws1_resp="$(curl -fsS -X POST -H "Content-Type: application/json" -d "$req_body" http://scorpiofs:2725/v3/workspaces)"
  ws1_id="$(printf "%s" "$ws1_resp" | sed -n "s/.*\"workspace_id\":\"\([^\"]*\)\".*/\1/p")"
  if [ -z "$ws1_id" ]; then
    echo "ERROR: failed to parse ws1_id from ${ws1_resp}" >&2
    exit 1
  fi
  ws1_mount="/var/lib/scorpiofs/store/workspaces-v3/${ws1_id}/mount"
  printf "build1-temp-residue-%s\n" "$run_id" > "${ws1_mount}/${probe_name}"
  test -f "${ws1_mount}/${probe_name}"
  mkdir -p "${state_root}/wk24-cow-1"
  (
    cd "$ws1_mount"
    HOME="${state_root}/wk24-cow-1" buck2 --isolation-dir wk24-cow-1 build //smoke:ok >/dev/null 2>&1
    HOME="${state_root}/wk24-cow-1" buck2 --isolation-dir wk24-cow-1 kill >/dev/null 2>&1 || true
  )
  rm -rf "${ws1_mount}/buck-out/wk24-cow-1" "${state_root}/wk24-cow-1"
  curl -fsS -X POST -H "Content-Type: application/json" -d "{\"discard_dirty\":true}" "http://scorpiofs:2725/v3/workspaces/${ws1_id}/destroy" >/dev/null
  ws1_id=""

  # Consecutive Build 2: mount fresh workspace for same view_id, verify zero residue from Build 1, run buck2 //smoke:ok, destroy
  ws2_resp="$(curl -fsS -X POST -H "Content-Type: application/json" -d "$req_body" http://scorpiofs:2725/v3/workspaces)"
  ws2_id="$(printf "%s" "$ws2_resp" | sed -n "s/.*\"workspace_id\":\"\([^\"]*\)\".*/\1/p")"
  if [ -z "$ws2_id" ]; then
    echo "ERROR: failed to parse ws2_id from ${ws2_resp}" >&2
    exit 1
  fi
  ws2_mount="/var/lib/scorpiofs/store/workspaces-v3/${ws2_id}/mount"
  if [ -e "${ws2_mount}/${probe_name}" ]; then
    echo "ERROR: CoW isolation violated; Build 1 probe file ${probe_name} leaked into Build 2 workspace ${ws2_id}" >&2
    exit 1
  fi
  mkdir -p "${state_root}/wk24-cow-2"
  (
    cd "$ws2_mount"
    HOME="${state_root}/wk24-cow-2" buck2 --isolation-dir wk24-cow-2 build //smoke:ok >/dev/null 2>&1
    HOME="${state_root}/wk24-cow-2" buck2 --isolation-dir wk24-cow-2 kill >/dev/null 2>&1 || true
  )
  rm -rf "${ws2_mount}/buck-out/wk24-cow-2" "${state_root}/wk24-cow-2"
  curl -fsS -X POST -H "Content-Type: application/json" -d "{\"discard_dirty\":true}" "http://scorpiofs:2725/v3/workspaces/${ws2_id}/destroy" >/dev/null
  ws2_id=""
  echo "[smoke] CoW isolation verified across consecutive builds (probe=${probe_name} absent in Build 2)"
' -- "${COW_VIEW_ID}" "${FIXTURE_SCOPE}" "${RUN_ID}"

# 13. Verify triple empty state after consecutive builds (WK-24)
verify_triple_empty_state "post-cow-builds"

# 14. Restart scorpiofs (wiping in-memory entries) + seed unmounted orphan dir + restart orion-worker (WK-24)
echo "[smoke] restarting scorpiofs and seeding unmounted orphan dir to verify startup disk-scan recovery (WK-24)"
compose restart scorpiofs >&2
for i in $(seq 1 60); do
  if compose exec -T buck2 curl -fsS http://scorpiofs:2725/health >/dev/null 2>&1; then
    break
  fi
  if [[ "$i" -eq 60 ]]; then
    echo "ERROR: scorpiofs did not become healthy after restart" >&2
    exit 1
  fi
  sleep 0.5
done

ORPHAN_DIR_NAME="wk24-orphan-${RUN_ID}"
compose exec -T scorpiofs mkdir -p "/var/lib/scorpiofs/store/workspaces-v3/${ORPHAN_DIR_NAME}"
compose exec -T buck2 test -d "/var/lib/scorpiofs/store/workspaces-v3/${ORPHAN_DIR_NAME}"

echo "[smoke] restarting orion-worker to trigger startup disk scan and reconciliation"
compose restart orion-worker >&2
for i in $(seq 1 60); do
  if compose logs --no-color orion-worker 2>&1 | grep -q "worker_boot_seq=2"; then
    break
  fi
  if [[ "$i" -eq 60 ]]; then
    echo "ERROR: orion-worker did not complete startup reconcile (worker_boot_seq=2) after restart" >&2
    exit 1
  fi
  sleep 0.5
done

if compose exec -T buck2 test -e "/var/lib/scorpiofs/store/workspaces-v3/${ORPHAN_DIR_NAME}"; then
  echo "ERROR: orion-worker startup disk scan did not remove unmounted orphan directory ${ORPHAN_DIR_NAME}" >&2
  exit 1
fi
echo "[smoke] verified orion-worker startup disk scan removed unmounted orphan ${ORPHAN_DIR_NAME} after scorpiofs restart"

# Allow restarted worker to finish WS registration, then run post-restart //smoke:ok build
sleep 2
python3 - "http://127.0.0.1:${HOST_PORT}" "${TOKEN_DIR}" "${ENVIRONMENT_ID}" "${FIXTURE_SCOPE}" "${FIXTURE_COMMIT_SHA}" "${RUN_ID}" <<'PY'
import json
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

base_url = sys.argv[1]
token_dir = Path(sys.argv[2])
env_id = sys.argv[3]
repo_path = sys.argv[4]
commit_sha = sys.argv[5]
run_id = sys.argv[6]

tok_write = (token_dir / "task_write.jwt").read_text(encoding="utf-8").strip()
tok_read = (token_dir / "task_read.jwt").read_text(encoding="utf-8").strip()


def http_json(method: str, path: str, token: str, payload=None, extra_headers=None):
    headers = {
        "Authorization": f"Bearer {token}",
        "X-Request-Id": f"req-{run_id}-restart-{int(time.time() * 1000)}",
    }
    data = None
    if payload is not None:
        data = json.dumps(payload).encode("utf-8")
        headers["Content-Type"] = "application/json"
    if extra_headers:
        headers.update(extra_headers)
    req = urllib.request.Request(base_url + path, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=15) as resp:
            return resp.status, json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as err:
        body = err.read().decode("utf-8", errors="replace")
        raise SystemExit(f"HTTP {err.code} on {method} {path}: {body}")


status, created = http_json(
    "POST",
    "/v1/tasks",
    tok_write,
    payload={
        "namespace": "orion.v1",
        "version": 1,
        "environment_id": env_id,
        "targets": ["//smoke:ok"],
        "source": {
            "repo_path": repo_path,
            "commit_sha": commit_sha,
        },
    },
    extra_headers={"Idempotency-Key": f"idem-{run_id}-post-restart"},
)
if status not in (200, 201, 202):
    raise SystemExit(f"unexpected post-restart create_task HTTP status: {status}")
task_id = created["task_id"]
print(f"[smoke] created post-restart //smoke:ok task_id={task_id}")

deadline = time.monotonic() + 60.0
final_task = None
last_task = None
while time.monotonic() < deadline:
    _, task_state = http_json("GET", f"/v1/tasks/{task_id}", tok_read)
    last_task = task_state
    if task_state.get("status") in ("succeeded", "failed", "cancelled"):
        final_task = task_state
        break
    time.sleep(0.5)

if final_task is None:
    raise SystemExit(f"timed out waiting for post-restart task {task_id} (last_state={last_task})")
if final_task.get("status") != "succeeded":
    raise SystemExit(f"expected post-restart //smoke:ok status=succeeded, got {final_task}")
print(f"[smoke] post-restart //smoke:ok task {task_id} reached status=succeeded")
PY

# 15. Final triple empty-state check after post-restart build (WK-24)
verify_triple_empty_state "post-restart-build"

# 16. Optional live worker restart, proxy stream-break, dual-restart preservation & hot recovery (WK-37)
if [[ "${TEST_WORKER_RECOVERY}" -eq 1 ]]; then
  echo "[wk37] starting live scorpiofs worker recovery verification (RUN_ID=${RUN_ID})"

  assert_zero_orphan_buck2() {
    local stage="$1"
    local attempt orphan_pids=""
    for attempt in $(seq 1 20); do
      orphan_pids="$(compose exec -T buck2 sh -c '
        for p in /proc/[0-9]*/comm; do
          [ -r "$p" ] || continue
          if [ "$(cat "$p" 2>/dev/null)" = "buck2" ]; then
            printf "%s\n" "$p"
          fi
        done
      ')"
      if [[ -z "${orphan_pids}" ]]; then
        return 0
      fi
      sleep 0.25
    done
    echo "ERROR: [${stage}] orphan buck2 process(es) detected: ${orphan_pids}" >&2
    exit 1
  }

  cancel_smoke_task() {
    local task_id="$1"
    python3 - "http://127.0.0.1:${HOST_PORT}" "${TOKEN_DIR}" "${RUN_ID}" "${task_id}" <<'PY'
import sys, time, urllib.error, urllib.request
from pathlib import Path

base_url, token_dir, run_id, task_id = sys.argv[1:5]
tok_write = (Path(token_dir) / "task_write.jwt").read_text(encoding="utf-8").strip()
req = urllib.request.Request(
    f"{base_url}/v1/tasks/{task_id}/cancel",
    data=b"{}",
    headers={
        "Authorization": f"Bearer {tok_write}",
        "Content-Type": "application/json",
        "X-Request-Id": f"req-{run_id}-cancel-{int(time.time()*1000)}",
    },
    method="POST",
)
try:
    with urllib.request.urlopen(req, timeout=15) as resp:
        _ = resp.read()
except urllib.error.HTTPError as err:
    if err.code not in (404, 409):
        raise SystemExit(f"cancel task {task_id} failed: HTTP {err.code} {err.read().decode('utf-8', errors='replace')}")
PY
  }

  submit_smoke_task() {
    local idem_suffix="$1"
    local expect_status="$2"
    python3 - "http://127.0.0.1:${HOST_PORT}" "${TOKEN_DIR}" "${ENVIRONMENT_ID}" "${FIXTURE_SCOPE}" "${FIXTURE_COMMIT_SHA}" "${RUN_ID}" "${idem_suffix}" "${expect_status}" <<'PY'
import json
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

base_url, token_dir, env_id, repo_path, commit_sha, run_id, idem_suffix, expect_status = sys.argv[1:9]
tok_write = (Path(token_dir) / "task_write.jwt").read_text(encoding="utf-8").strip()
tok_read = (Path(token_dir) / "task_read.jwt").read_text(encoding="utf-8").strip()

def http_json(method, path, token, payload=None, extra_headers=None):
    headers = {"Authorization": f"Bearer {token}", "X-Request-Id": f"req-{run_id}-{idem_suffix}-{int(time.time()*1000)}"}
    data = None
    if payload is not None:
        data = json.dumps(payload).encode("utf-8")
        headers["Content-Type"] = "application/json"
    if extra_headers:
        headers.update(extra_headers)
    req = urllib.request.Request(base_url + path, data=data, headers=headers, method=method)
    with urllib.request.urlopen(req, timeout=15) as resp:
        return resp.status, json.loads(resp.read().decode("utf-8"))

_, created = http_json(
    "POST",
    "/v1/tasks",
    tok_write,
    payload={
        "namespace": "orion.v1",
        "version": 1,
        "environment_id": env_id,
        "targets": ["//smoke:ok"],
        "source": {"repo_path": repo_path, "commit_sha": commit_sha},
    },
    extra_headers={"Idempotency-Key": f"idem-{run_id}-{idem_suffix}"},
)
task_id = created["task_id"]
attempt_id = created["attempt_id"]
print(f"[wk37] submitted task_id={task_id} attempt_id={attempt_id} (expect={expect_status})", file=sys.stderr)

if expect_status == "async":
    print(task_id)
    sys.exit(0)

if expect_status == "stays_queued":
    time.sleep(3.0)
    _, st = http_json("GET", f"/v1/tasks/{task_id}", tok_read)
    if st.get("status") not in ("pending", "queued"):
        raise SystemExit(f"expected degraded worker to refuse task {task_id} (stay pending/queued), got {st}")
    print(f"[wk37] verified degraded worker refused task {task_id} (status={st.get('status')})", file=sys.stderr)
    print(task_id)
    sys.exit(0)

deadline = time.monotonic() + 90.0
final_task = None
while time.monotonic() < deadline:
    _, st = http_json("GET", f"/v1/tasks/{task_id}", tok_read)
    if st.get("status") in ("succeeded", "failed", "cancelled"):
        final_task = st
        break
    time.sleep(0.3)

if final_task is None:
    raise SystemExit(f"timed out waiting for task {task_id}")
if expect_status != "any" and final_task.get("status") != expect_status:
    raise SystemExit(f"expected task {task_id} status={expect_status}, got {final_task}")
print(f"[wk37] task {task_id} finished status={final_task.get('status')}", file=sys.stderr)
PY
  }

  WK37_PROXY_PL="${SMOKE_DIR}/wk37_proxy.pl"
  cat >"${WK37_PROXY_PL}" <<'PERL'
use strict;
use warnings;
use IO::Socket::INET;
$SIG{CHLD} = 'IGNORE';
$| = 1;
my $mode = $ENV{PROXY_MODE} // 'drop_allow_cancel';
my $server = IO::Socket::INET->new(
    LocalAddr => '0.0.0.0',
    LocalPort => 2730,
    Proto     => 'tcp',
    Listen    => 32,
    ReuseAddr => 1,
) or die "proxy listen failed: $!";
print "PROXY_READY mode=$mode\n";

while (my $client = $server->accept()) {
    my $pid = fork();
    next unless defined $pid;
    if ($pid > 0) {
        close($client);
        next;
    }
    close($server);
    binmode($client);
    my $hdr = '';
    while ($hdr !~ /\r\n\r\n/s) {
        my $buf = '';
        my $n = sysread($client, $buf, 4096);
        last if !$n;
        $hdr .= $buf;
    }
    my ($head, $body) = split(/\r\n\r\n/s, $hdr, 2);
    exit 0 unless defined $head;
    $body //= '';
    my ($req_line) = split(/\r\n/, $head);
    my ($method, $path) = split(/\s+/, $req_line);
    my $cl = 0;
    if ($head =~ /^Content-Length:\s*(\d+)/mi) {
        $cl = $1;
    }
    while (length($body) < $cl) {
        my $buf = '';
        my $n = sysread($client, $buf, $cl - length($body));
        last if !$n;
        $body .= $buf;
    }

    if ($method eq 'POST' && $path =~ m{^/v1/exec/[^/]+/cancel$} && $mode eq 'drop_block_cancel') {
        my $resp_body = '{"code":"PROXY_BLOCKED_CANCEL","message":"simulated blocked cancel"}';
        my $resp = "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: "
            . length($resp_body) . "\r\nConnection: close\r\n\r\n$resp_body";
        syswrite($client, $resp);
        close($client);
        print "PROXY_EVENT CANCEL_BLOCKED path=$path\n";
        exit 0;
    }

    my $up = IO::Socket::INET->new(
        PeerAddr => 'buck2',
        PeerPort => 2730,
        Proto    => 'tcp',
        Timeout  => 15,
    );
    if (!$up) {
        my $resp_body = '{"code":"PROXY_UPSTREAM_ERR","message":"cannot connect to buck2:2730"}';
        syswrite($client, "HTTP/1.1 502 Bad Gateway\r\nContent-Type: application/json\r\nContent-Length: " . length($resp_body) . "\r\nConnection: close\r\n\r\n$resp_body");
        close($client);
        exit 0;
    }
    binmode($up);
    if ($method eq 'POST' && $path eq '/v1/exec' && $mode eq 'drop_block_cancel') {
        # Inject a deterministic slow CoW target into THIS attempt's private scorpiofs mount
        # so the real buck2 process stays genuinely in-flight (materializing .inflight_execs
        # and buck-out/<iso>) while /cancel is blocked and buck2 is SIGKILLed.
        if ($body =~ /"cwd"\s*:\s*"([^"]+)"/) {
            my $ws_cwd = $1;
            my $buck_file = "$ws_cwd/smoke/BUCK";
            if (open(my $bfh, '>>', $buck_file)) {
                print $bfh "\nsmoke_cmd(\n    name = \"wk37_slow\",\n    out = \"slow.txt\",\n    cmd = \"sleep 20 && echo slow > \\\"\\\$1\\\"\",\n)\n";
                close($bfh);
                $body =~ s{"//smoke:ok"}{"//smoke:wk37_slow"}g;
                $head =~ s/\r\nContent-Length:[^\r\n]*//ig;
                $head .= "\r\nContent-Length: " . length($body);
                print "PROXY_EVENT INJECTED_SLOW_TARGET cwd=$ws_cwd\n";
            }
        }
    }
    $head =~ s/\r\nConnection:[^\r\n]*//ig;
    syswrite($up, "$head\r\nConnection: close\r\n\r\n$body");

    if ($method eq 'POST' && $path eq '/v1/exec') {
        my $resp_buf = '';
        while ($resp_buf !~ /\r\n\r\n/s) {
            my $chunk = '';
            my $n = sysread($up, $chunk, 4096);
            last if !$n;
            $resp_buf .= $chunk;
        }
        my ($rhead, $rbody) = split(/\r\n\r\n/s, $resp_buf, 2);
        $rbody //= '';
        if ($rhead =~ m{^HTTP/\S+\s+200}) {
            # Wait for at least one byte of NDJSON body (proving buck2 started)
            while (length($rbody) == 0) {
                my $chunk = '';
                my $n = sysread($up, $chunk, 4096);
                last if !$n;
                $rbody .= $chunk;
            }
            # Truncate mid-stream and drop client socket!
            my $partial = substr($rbody, 0, length($rbody) > 16 ? 16 : length($rbody));
            syswrite($client, "$rhead\r\n\r\n$partial");
            close($client);
            print "PROXY_EVENT EXEC_STREAM_BROKEN mode=$mode\n";
            if ($mode eq 'drop_block_cancel') {
                # Keep upstream alive briefly while caller kills buck2 mid-flight
                sleep 15;
            }
            close($up);
            exit 0;
        } else {
            syswrite($client, $resp_buf);
            while (1) {
                my $chunk = '';
                my $n = sysread($up, $chunk, 4096);
                last if !$n;
                syswrite($client, $chunk);
            }
            close($up);
            close($client);
            exit 0;
        }
    }

    while (1) {
        my $chunk = '';
        my $n = sysread($up, $chunk, 4096);
        last if !$n;
        syswrite($client, $chunk);
    }
    if ($method eq 'POST' && $path =~ m{^/v1/exec/[^/]+/cancel$}) {
        print "PROXY_EVENT CANCEL_FORWARDED path=$path\n";
    }
    close($up);
    close($client);
    exit 0;
}
PERL
  chmod 644 "${WK37_PROXY_PL}"

  WORKER_IMG="$(compose images -q orion-worker | head -n 1)"
  WORKER_NET="${PROJECT_NAME}_orion-worker-net"
  PROXY_NAME="${PROJECT_NAME}-wk37-proxy"
  PROXY_WORKER_NAME="${PROJECT_NAME}-wk37-worker"

  start_wk37_proxy_and_worker() {
    local proxy_mode="$1"
    compose stop orion-worker >&2
    docker rm -f "${PROXY_WORKER_NAME}" "${PROXY_NAME}" >/dev/null 2>&1 || true
    docker run -d --name "${PROXY_NAME}" \
      --network "${WORKER_NET}" \
      -e "PROXY_MODE=${proxy_mode}" \
      -v "${WK37_PROXY_PL}:/tmp/wk37_proxy.pl:ro" \
      --mount "type=bind,src=${STORE_DIR},dst=/var/lib/scorpiofs/store,bind-propagation=rslave" \
      --entrypoint /usr/bin/perl \
      "${WORKER_IMG}" /tmp/wk37_proxy.pl >/dev/null
    for i in $(seq 1 40); do
      if docker logs "${PROXY_NAME}" 2>&1 | grep -q "PROXY_READY"; then
        break
      fi
      sleep 0.2
    done
    compose run -d --no-deps --name "${PROXY_WORKER_NAME}" \
      -e "ORION_WORKER_BUCK2_AGENT_URL=http://${PROXY_NAME}:2730" \
      orion-worker >/dev/null
    for i in $(seq 1 60); do
      if docker logs "${PROXY_WORKER_NAME}" 2>&1 | grep -q "orion-worker startup reconcile clean"; then
        break
      fi
      if [[ "$i" -eq 60 ]]; then
        echo "ERROR: proxy worker failed startup reconcile (mode=${proxy_mode})" >&2
        docker logs "${PROXY_WORKER_NAME}" >&2 || true
        exit 1
      fi
      sleep 0.3
    done
    sleep 1
  }

  stop_wk37_proxy_and_worker() {
    docker rm -f "${PROXY_WORKER_NAME}" "${PROXY_NAME}" >/dev/null 2>&1 || true
  }

  # --- Scenario A: Mid-build single-container orion-worker restart ---
  echo "[wk37-scp] Scenario A: mid-build single-container orion-worker restart"
  # Create a real scorpiofs workspace, add a slow CoW target, launch a real buck2-agent /v1/exec
  # under the current reconcile owner, confirm buck2 process + .inflight_execs are live, then
  # restart ONLY orion-worker!
  SCENA_WS_ID="$(compose exec -T buck2 sh -ec '
    owner_json="$(cat /var/lib/orion-buck2-state/.reconcile_owner.json)"
    sess_id="$(printf "%s" "$owner_json" | sed -n "s/.*\"session_id\"[[:space:]]*:[[:space:]]*\"\([^\"]*\)\".*/\1/p")"
    epoch="$(printf "%s" "$owner_json" | sed -n "s/.*\"agent_epoch\"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p")"
    req_ws="{\"target\":{\"kind\":\"view\",\"view_id\":\"'"${COW_VIEW_ID}"'\"},\"scope\":\"'"${FIXTURE_SCOPE}"'\",\"delivery\":\"full\",\"upper_policy\":\"private\"}"
    ws_resp="$(curl -fsS -X POST -H "Content-Type: application/json" -d "$req_ws" http://scorpiofs:2725/v3/workspaces)"
    ws_id="$(printf "%s" "$ws_resp" | sed -n "s/.*\"workspace_id\":\"\([^\"]*\)\".*/\1/p")"
    ws_mount="/var/lib/scorpiofs/store/workspaces-v3/${ws_id}/mount"
    cat >> "${ws_mount}/smoke/BUCK" <<EOF

smoke_cmd(
    name = "wk37_slow",
    out = "slow.txt",
    cmd = "sleep 15 && echo slow > \"\$1\"",
)
EOF
    exec_body="{\"exec_id\":\"exec-wk37-scp-restart\",\"attempt_iso\":\"wk37-scp-restart\",\"cwd\":\"${ws_mount}\",\"targets\":[\"//smoke:wk37_slow\"],\"session_id\":\"${sess_id}\",\"agent_epoch\":${epoch}}"
    curl -sS -X POST -H "Content-Type: application/json" -d "$exec_body" http://127.0.0.1:2730/v1/exec >/dev/null 2>&1 &
    for i in $(seq 1 40); do
      if [ -f /var/lib/orion-buck2-state/.inflight_execs/exec-wk37-scp-restart.json ]; then
        break
      fi
      sleep 0.2
    done
    test -f /var/lib/orion-buck2-state/.inflight_execs/exec-wk37-scp-restart.json
    printf "%s" "$ws_id"
  ')"
  echo "[wk37-scp] Scenario A live build running in scorpiofs workspace=${SCENA_WS_ID}; restarting ONLY orion-worker"
  compose restart orion-worker >&2
  for i in $(seq 1 60); do
    if compose logs --no-color orion-worker 2>&1 | grep -q "worker_boot_seq=3"; then
      break
    fi
    if [[ "$i" -eq 60 ]]; then
      echo "ERROR: [wk37-scp] Scenario A orion-worker did not complete startup reconcile (boot_seq=3)" >&2
      exit 1
    fi
    sleep 0.5
  done
  assert_zero_orphan_buck2 "wk37-scp-scenario-a"
  verify_triple_empty_state "wk37-scp-scenario-a"
  sleep 1
  submit_smoke_task "wk37-scp-post-restart" "succeeded"
  verify_triple_empty_state "wk37-scp-post-restart"
  echo "[wk37-scp] Scenario A PASSED"

  # --- Scenario B: Live proxy NDJSON stream break WITH confirmed /cancel ---
  echo "[wk37-scp] Scenario B: live proxy NDJSON stream break with confirmed /cancel"
  start_wk37_proxy_and_worker "drop_allow_cancel"
  submit_smoke_task "wk37-scp-break-allow" "failed"
  if ! docker logs "${PROXY_NAME}" 2>&1 | grep -q "EXEC_STREAM_BROKEN"; then
    echo "ERROR: [wk37-scp] Scenario B proxy did not observe EXEC_STREAM_BROKEN" >&2
    exit 1
  fi
  if ! docker logs "${PROXY_NAME}" 2>&1 | grep -q "CANCEL_FORWARDED"; then
    echo "ERROR: [wk37-scp] Scenario B proxy did not forward /cancel" >&2
    exit 1
  fi
  assert_zero_orphan_buck2 "wk37-scp-scenario-b"
  verify_triple_empty_state "wk37-scp-scenario-b"
  stop_wk37_proxy_and_worker
  compose start orion-worker >&2
  sleep 2
  submit_smoke_task "wk37-scp-post-break-ok" "succeeded"
  verify_triple_empty_state "wk37-scp-post-break-ok"
  echo "[wk37-scp] Scenario B PASSED"

  # --- Scenario C: Live proxy stream break + blocked /cancel -> dual restart -> preserve -> guards -> hot clear -> clear-dirty -> recover ---
  echo "[wk37-scp] Scenario C: live proxy stream break + blocked /cancel + dual restart + ordered recovery"
  start_wk37_proxy_and_worker "drop_block_cancel"
  SCENC_TASK_ID="$(submit_smoke_task "wk37-scp-break-block" "async")"
  # Wait for proxy to inject slow target + block /cancel AND worker to persist .worker_dirty_workspaces.json
  for i in $(seq 1 80); do
    if docker logs "${PROXY_NAME}" 2>&1 | grep -q "INJECTED_SLOW_TARGET" \
      && docker logs "${PROXY_NAME}" 2>&1 | grep -q "CANCEL_BLOCKED" \
      && docker exec "${PROXY_WORKER_NAME}" test -f /var/lib/orion-worker/auth/.worker_dirty_workspaces.json; then
      break
    fi
    if [[ "$i" -eq 80 ]]; then
      echo "ERROR: [wk37-scp] Scenario C did not trigger INJECTED_SLOW_TARGET + CANCEL_BLOCKED + .worker_dirty_workspaces.json" >&2
      docker logs "${PROXY_NAME}" >&2 || true
      docker logs "${PROXY_WORKER_NAME}" >&2 || true
      exit 1
    fi
    sleep 0.2
  done

  PRESERVED_WS_ID="$(compose exec -T scorpiofs sh -ec '
    resp="$(curl -fsS http://127.0.0.1:2725/v3/workspaces)"
    printf "%s" "$resp" | sed -n "s/.*\"workspace_id\":\"\([^\"]*\)\".*/\1/p"
  ')"
  if [[ -z "${PRESERVED_WS_ID}" ]]; then
    echo "ERROR: [wk37-scp] Scenario C expected preserved scorpiofs workspace after UnconfirmedStop" >&2
    exit 1
  fi

  # Verify organically materialized .inflight_execs AND residual buck-out/<iso> BEFORE crash-killing buck2
  SCENC_SAW_ARTIFACTS=0
  for i in $(seq 1 50); do
    if compose exec -T buck2 sh -c '
      ws_mount="/var/lib/scorpiofs/store/workspaces-v3/'"${PRESERVED_WS_ID}"'/mount"
      [ -n "$(ls -A /var/lib/orion-buck2-state/.inflight_execs 2>/dev/null)" ] && [ -d "${ws_mount}/buck-out" ] && [ -n "$(ls -A "${ws_mount}/buck-out" 2>/dev/null)" ]
    ' 2>/dev/null; then
      SCENC_SAW_ARTIFACTS=1
      break
    fi
    sleep 0.2
  done
  if [[ "${SCENC_SAW_ARTIFACTS}" -ne 1 ]]; then
    echo "ERROR: [wk37-scp] Scenario C did not observe organic .inflight_execs and buck-out/<iso> before SIGKILL" >&2
    exit 1
  fi

  # Crash-kill buck2 mid-flight so real startup converts .inflight_execs -> .agent_degraded.json (ZERO synthetic markers!)
  compose kill -s SIGKILL buck2 >&2 || true
  stop_wk37_proxy_and_worker
  cancel_smoke_task "${SCENC_TASK_ID}"
  echo "[wk37-scp] preserved scorpiofs workspace after UnconfirmedStop: ${PRESERVED_WS_ID}"

  # Start BOTH buck2 and orion-worker (dual restart!) and require organic HTTP 503 + .agent_degraded.json
  compose up -d --no-deps buck2 >&2
  b_code=""
  for i in $(seq 1 40); do
    b_code="$(compose exec -T scorpiofs curl -s -o /dev/null -w '%{http_code}' http://buck2:2730/health || true)"
    if [[ "${b_code}" == "503" ]]; then
      break
    fi
    sleep 0.3
  done
  if [[ "${b_code}" != "503" ]]; then
    echo "ERROR: [wk37-scp] expected buck2 /health == 503 organically after crash dual restart, got '${b_code}'" >&2
    exit 1
  fi
  if ! compose exec -T buck2 test -f /var/lib/orion-buck2-state/.agent_degraded.json; then
    echo "ERROR: [wk37-scp] expected organic .agent_degraded.json after buck2 crash restart" >&2
    exit 1
  fi
  echo "[wk37-scp] verified buck2 organically restarted into persistent DEGRADED mode (HTTP 503 + .agent_degraded.json)"

  # Start orion-worker (dual restart!) and verify it starts DEGRADED and preserves scorpiofs workspace
  compose up -d --no-deps orion-worker >&2
  for i in $(seq 1 60); do
    if compose logs --no-color orion-worker 2>&1 | grep -q "orion-worker starting in DEGRADED mode:"; then
      break
    fi
    if [[ "$i" -eq 60 ]]; then
      echo "ERROR: [wk37-scp] orion-worker did not start in DEGRADED mode after dual restart" >&2
      exit 1
    fi
    sleep 0.3
  done
  STILL_WS="$(compose exec -T scorpiofs curl -fsS http://127.0.0.1:2725/v3/workspaces)"
  if [[ "${STILL_WS}" != *"${PRESERVED_WS_ID}"* ]]; then
    echo "ERROR: [wk37-scp] preserved scorpiofs workspace ${PRESERVED_WS_ID} was destroyed during dual restart!" >&2
    exit 1
  fi
  REFUSED_TASK_ID="$(submit_smoke_task "wk37-scp-degraded-refuse" "stays_queued")"
  cancel_smoke_task "${REFUSED_TASK_ID}"
  echo "[wk37-scp] verified dual restart preserved scorpiofs workspace ${PRESERVED_WS_ID} & degraded worker refused new task"

  # Verify negative recovery guards live with explicit error-message assertions:
  # 1) offline clear-degraded WITHOUT --agent-url while buck2 is live -> fails with EWOULDBLOCK
  GUARD1_OUT=""
  if GUARD1_OUT="$(compose exec -T buck2 /usr/local/bin/orion-worker buck2-agent --state-root /var/lib/orion-buck2-state clear-degraded --verify-clean 2>&1)"; then
    echo "ERROR: [wk37-scp] offline clear-degraded without --agent-url unexpectedly succeeded while buck2 live" >&2
    exit 1
  fi
  if [[ "${GUARD1_OUT}" != *"EWOULDBLOCK"* ]]; then
    echo "ERROR: [wk37-scp] offline clear-degraded failed without EWOULDBLOCK: ${GUARD1_OUT}" >&2
    exit 1
  fi
  # 2) online clear-dirty-state while orion-worker is live -> fails with EWOULDBLOCK
  GUARD2_OUT=""
  if GUARD2_OUT="$(compose exec -T orion-worker /usr/local/bin/orion-worker clear-dirty-state --verify-clean --buck2-agent-url http://buck2:2730 --work-root /var/lib/orion-worker --cache-root /var/cache/orion-worker --workspace-backend scorpiofs --scorpio-endpoint http://scorpiofs:2725 --scorpio-store-root /var/lib/scorpiofs/store 2>&1)"; then
    echo "ERROR: [wk37-scp] online clear-dirty-state unexpectedly succeeded while worker live" >&2
    exit 1
  fi
  if [[ "${GUARD2_OUT}" != *"EWOULDBLOCK"* ]]; then
    echo "ERROR: [wk37-scp] online clear-dirty-state failed without EWOULDBLOCK: ${GUARD2_OUT}" >&2
    exit 1
  fi
  # 3) Remove ONLY state_root/<iso> first so residual <cwd>/buck-out/<iso> is isolated,
  #    then assert hot clear-degraded fails SPECIFICALLY citing buck-out!
  compose exec -T buck2 sh -ec '
    for e in /var/lib/orion-buck2-state/*; do
      [ -e "$e" ] || continue
      rm -rf "$e"
    done
  '
  GUARD3_OUT=""
  if GUARD3_OUT="$(compose exec -T buck2 /usr/local/bin/orion-worker buck2-agent --state-root /var/lib/orion-buck2-state clear-degraded --verify-clean --agent-url http://127.0.0.1:2730 2>&1)"; then
    echo "ERROR: [wk37-scp] clear-degraded unexpectedly succeeded while residual buck-out existed" >&2
    exit 1
  fi
  if [[ "${GUARD3_OUT}" != *"buck-out"* ]]; then
    echo "ERROR: [wk37-scp] hot clear-degraded failed for unexpected reason instead of isolated residual buck-out: ${GUARD3_OUT}" >&2
    exit 1
  fi
  echo "[wk37-scp] verified all 3 negative recovery guards with exact isolated error assertions (offline EWOULDBLOCK, online EWOULDBLOCK, isolated residual buck-out refusal)"

  # Clean remaining residual buck-out/<iso> & preserved scorpiofs workspace
  compose exec -T buck2 sh -ec '
    ws_mount="/var/lib/scorpiofs/store/workspaces-v3/'"${PRESERVED_WS_ID}"'/mount"
    rm -rf "${ws_mount}/buck-out"/* 2>/dev/null || true
    curl -fsS -X POST -H "Content-Type: application/json" -d "{\"discard_dirty\":true}" "http://scorpiofs:2725/v3/workspaces/'"${PRESERVED_WS_ID}"'/destroy" >/dev/null
  '
  # Live hot clear-degraded WITHOUT restarting buck2 -> /health IMMEDIATELY returns 200!
  compose exec -T buck2 /usr/local/bin/orion-worker buck2-agent --state-root /var/lib/orion-buck2-state clear-degraded --verify-clean --agent-url http://127.0.0.1:2730
  HOT_CODE="$(compose exec -T buck2 curl -sS -o /dev/null -w '%{http_code}' http://127.0.0.1:2730/health)"
  if [[ "${HOT_CODE}" != "200" ]]; then
    echo "ERROR: [wk37-scp] expected immediate HTTP 200 after hot clear-degraded without restart, got ${HOT_CODE}" >&2
    exit 1
  fi
  echo "[wk37-scp] verified live hot clear-degraded immediately restored buck2 /health to HTTP 200 without restart"

  # Stop orion-worker, run offline clear-dirty-state --verify-clean, restart orion-worker
  compose stop orion-worker >&2
  compose run --rm --no-deps --entrypoint /usr/local/bin/orion-worker orion-worker \
    clear-dirty-state --verify-clean \
    --buck2-agent-url http://buck2:2730 \
    --work-root /var/lib/orion-worker \
    --cache-root /var/cache/orion-worker \
    --workspace-backend scorpiofs \
    --scorpio-endpoint http://scorpiofs:2725 \
    --scorpio-store-root /var/lib/scorpiofs/store
  compose start orion-worker >&2
  sleep 2
  submit_smoke_task "wk37-scp-post-full-recovery" "succeeded"
  assert_zero_orphan_buck2 "wk37-scp-post-full-recovery"
  verify_triple_empty_state "wk37-scp-post-full-recovery"
  echo "[wk37-scp] Scenario C PASSED — full dual-restart scorpiofs recovery verified"
fi

echo "OK: worker-compose-smoke.sh positive, negative, CoW isolation, and restart recovery flows passed (RUN_ID=${RUN_ID})"
