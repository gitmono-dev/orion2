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
  RUN_ID=<id> bash scripts/deploy/worker-compose-smoke.sh
EOF
}

if [[ $# -gt 0 ]]; then
  case "$1" in
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "ERROR: unknown argument: $1" >&2
      usage
      exit 2
      ;;
  esac
fi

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

echo "OK: worker-compose-smoke.sh positive and negative flows passed (RUN_ID=${RUN_ID})"
