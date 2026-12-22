#!/usr/bin/env bash
set -euo pipefail
umask 077

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
MODE="${1:-}"
[[ "${MODE}" == "secure" || "${MODE}" == "protocol" || "${MODE}" == "retry-targets" || "${MODE}" == "sse" || "${MODE}" == "dependency-failure" || "${MODE}" == "lease-recovery" || "${MODE}" == "reconnect" || "${MODE}" == "recovery" ]] || { printf 'usage: staging-worker-smoke.sh secure|protocol|retry-targets|sse|dependency-failure|lease-recovery|reconnect|recovery\n' >&2; exit 2; }
[[ "${RUN_ID:-}" =~ ^[a-z0-9][a-z0-9-]{0,48}$ ]] || { printf 'RUN_ID is required and must be valid\n' >&2; exit 1; }
source "${ROOT}/scripts/test-infra/common.sh"
load_manifest
WORK="${MANIFEST_DIR}/staging-worker-${MODE}"
[[ ! -e "${WORK}" ]] || { printf 'staging worker work directory already exists\n' >&2; exit 1; }
mkdir -p "${WORK}/secrets" "${WORK}/ca"
CONTAINER="orion2-staging-proxy-${RUN_ID}"
UPSTREAM_PID=""
CLIENT_PID=""
cleanup() {
  local result=$?
  trap - EXIT
  set +e
  docker rm -f "${CONTAINER}" >/dev/null 2>&1
  if [[ -n "${CLIENT_PID}" ]]; then
    kill "${CLIENT_PID}" >/dev/null 2>&1
    wait "${CLIENT_PID}" >/dev/null 2>&1
  fi
  if [[ -n "${UPSTREAM_PID}" ]]; then
    kill "${UPSTREAM_PID}" >/dev/null 2>&1
    wait "${UPSTREAM_PID}" >/dev/null 2>&1
  fi
  rm -rf -- "${WORK}"
  if [[ ( "${MODE}" == "retry-targets" || "${MODE}" == "sse" || "${MODE}" == "dependency-failure" || "${MODE}" == "lease-recovery" ) && -n "${ORION_STAGING_RECORD_ROOT:-}" ]]; then
    if [[ -n "${ORION_STAGING_EXPECTED_RECORD:-}" ]]; then
      rm -f -- "${ORION_STAGING_EXPECTED_RECORD}"
    fi
    rm -f -- "${ORION_STAGING_RECORD_ROOT}/${RUN_ID}/retry-source-provenance.json"
    rm -f -- "${ORION_STAGING_RECORD_ROOT}/${RUN_ID}/sse-source-provenance.json"
    rm -f -- "${ORION_STAGING_RECORD_ROOT}/${RUN_ID}/recovery-source-provenance.json"
    rm -f -- "${ORION_STAGING_RECORD_ROOT}/${RUN_ID}/lease-source-provenance.json"
    if [[ -d "${ORION_STAGING_RECORD_ROOT}/${RUN_ID}" ]]; then
      rmdir -- "${ORION_STAGING_RECORD_ROOT}/${RUN_ID}"
    fi
    if [[ "${ORION_STAGING_RECORD_ROOT}" != "${MANIFEST_DIR}" && -d "${ORION_STAGING_RECORD_ROOT}" ]]; then
      rmdir -- "${ORION_STAGING_RECORD_ROOT}"
    fi
  fi
  exit "${result}"
}
trap cleanup EXIT

fail() {
  printf '%s\n' "$1" >&2
  exit 1
}

LISTEN="${ORION_TEST_STAGING_LISTEN:-127.0.0.1:8081}"
LISTEN_IP="${LISTEN%:*}"
LISTEN_PORT="${LISTEN##*:}"
SOURCE_CIDR="${ORION_TEST_STAGING_SOURCE_CIDR:-127.0.0.0/24}"
[[ "${LISTEN}" == "${LISTEN_IP}:${LISTEN_PORT}" && "${LISTEN_PORT}" =~ ^[0-9]+$ ]] || fail "staging listen address is invalid"
python3 - "${LISTEN_IP}" "${LISTEN_PORT}" <<'PY'
import ipaddress
import socket
import sys
import time

address = ipaddress.ip_address(sys.argv[1])
port = int(sys.argv[2])
if address.version != 4 or not (address.is_private or address.is_loopback) or address.is_unspecified or address.is_multicast:
    raise SystemExit("staging listen address is not approved")
if not 1 <= port <= 65535:
    raise SystemExit("staging listen port is invalid")
for attempt in range(50):
    try:
        for host, candidate in (("127.0.0.1", 8080), (str(address), port)):
            sock = socket.socket()
            try:
                sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                sock.bind((host, candidate))
            finally:
                sock.close()
    except OSError:
        if attempt == 49:
            raise
        time.sleep(0.1)
    else:
        break
PY
[[ -z "$(docker ps -aq --filter "name=^/${CONTAINER}$")" ]] || fail "staging proxy container already exists"

SERVER_BIN="${ORION_SERVER_BIN:?ORION_SERVER_BIN must explicitly locate the server}"
if [[ -z "${ORION_STAGING_WORKER_BIN:-}" ]]; then
  timeout 180 cargo build -p orion-test-support --bin staging-worker
  WORKER_BIN="${ROOT}/target/debug/staging-worker"
else
  WORKER_BIN="${ORION_STAGING_WORKER_BIN}"
fi
for binary in "${SERVER_BIN}" "${WORKER_BIN}"; do
  [[ "${binary}" == /* && -f "${binary}" && ! -L "${binary}" && -x "${binary}" ]] || fail "staging binaries must be explicit executable regular files"
done

MODE_ID="${MODE//-/_}"
STAGING_ROLE="orion2_staging_${MODE_ID}"
STAGING_DB="ors_${MODE_ID}_${RUN_ID//-/_}"
STAGING_BUCKET="or2-${MODE}-${RUN_ID}"
STAGING_ROLE="${STAGING_ROLE}" STAGING_MODE="${MODE}" python3 - "${WORK}" "${POSTGRES_PORT}" "${STAGING_DB}" <<'PY'
import os
from pathlib import Path
import secrets
import sys

work = Path(sys.argv[1])
pg_port, database = sys.argv[2:]
role = os.environ["STAGING_ROLE"]
mode = os.environ["STAGING_MODE"]
password = secrets.token_hex(24)
values = {
    "database-url": f"postgresql://{role}:{password}@127.0.0.1:{pg_port}/{database}",
    "jwt-hmac": secrets.token_hex(48),
    "s3-access": f"or2-{mode}-{os.environ['RUN_ID']}",
    "s3-secret": secrets.token_hex(32),
}
for name, value in values.items():
    path = work / "secrets" / name
    with open(path, "w", encoding="utf-8") as output:
        output.write(value)
    path.chmod(0o600)
sql = (
    f"CREATE ROLE {role} LOGIN PASSWORD '{password}';\n"
    f'CREATE DATABASE "{database}" OWNER {role};\n'
)
path = work / "create-role.sql"
path.write_text(sql, encoding="utf-8")
path.chmod(0o600)
PY
timeout 30 docker exec -i "orion2-${RUN_ID}-postgres-1" \
  psql -U orion2 -d "${ORION_TEST_PG_DB}" -v ON_ERROR_STOP=1 \
  < "${WORK}/create-role.sql" >/dev/null
STORAGE_CONTAINER="orion2-${RUN_ID}-rustfs-init-1"
timeout 30 docker exec "${STORAGE_CONTAINER}" /bin/sh -c \
  'umask 077; printf "%s" "${ORION_TEST_S3_ACCESS_KEY_ID}" > /tmp/staging-admin-id; printf "%s" "${ORION_TEST_S3_SECRET_ACCESS_KEY}" > /tmp/staging-admin-secret'
chmod 0644 "${WORK}/secrets/s3-access" "${WORK}/secrets/s3-secret"
timeout 30 docker cp "${WORK}/secrets/s3-access" "${STORAGE_CONTAINER}:/tmp/staging-server-id" >/dev/null
timeout 30 docker cp "${WORK}/secrets/s3-secret" "${STORAGE_CONTAINER}:/tmp/staging-server-secret" >/dev/null
timeout 30 docker cp "${ROOT}/scripts/deploy/bootstrap-storage.sh" "${STORAGE_CONTAINER}:/tmp/staging-bootstrap.sh" >/dev/null
timeout 180 docker exec \
  -e ORION_STORAGE_ADMIN_ACCESS_KEY_FILE=/tmp/staging-admin-id \
  -e ORION_STORAGE_ADMIN_SECRET_KEY_FILE=/tmp/staging-admin-secret \
  -e ORION_STORAGE_SERVER_ACCESS_KEY_FILE=/tmp/staging-server-id \
  -e ORION_STORAGE_SERVER_SECRET_KEY_FILE=/tmp/staging-server-secret \
  -e ORION_STORAGE_BUCKET="${STAGING_BUCKET}" \
  -e ORION_STORAGE_POLICY_NAME="orion2-${MODE}-${RUN_ID}-staging" \
  -e ORION_STORAGE_ENDPOINT=http://rustfs:9000 \
  "${STORAGE_CONTAINER}" /bin/sh /tmp/staging-bootstrap.sh
timeout 30 docker exec --user 0 "${STORAGE_CONTAINER}" /bin/sh -c \
  'rm -f /tmp/staging-admin-id /tmp/staging-admin-secret /tmp/staging-server-id /tmp/staging-server-secret /tmp/staging-bootstrap.sh'
chmod 0600 "${WORK}/secrets/s3-access" "${WORK}/secrets/s3-secret"

export ORION_STAGING_RECOVERY_REEXEC=1 ORION_STAGING_RECOVERY_BUCKET="${STAGING_BUCKET}"
export ORION_STAGING_RECOVERY_JWT_ISSUER=https://orion2.internal/issuer
export ORION_STAGING_RECOVERY_JWT_AUDIENCE=orion.v1.server
export ORION_STAGING_RECOVERY_JWT_KEY_ID=orion2-current
export ORION_STAGING_RECOVERY_LOCK_KEY="staging-worker-${RUN_ID}"
env \
  ORION_LISTEN=127.0.0.1:8080 \
  ORION_DATABASE_URL_FILE="${WORK}/secrets/database-url" \
  ORION_JWT_HMAC_SECRET_FILE="${WORK}/secrets/jwt-hmac" \
  ORION_JWT_ISSUER=https://orion2.internal/issuer \
  ORION_JWT_AUDIENCE=orion.v1.server \
  ORION_JWT_CURRENT_KEY_ID=orion2-current \
  ORION_S3_ENDPOINT="${RUSTFS_ENDPOINT}" \
  ORION_S3_BUCKET="${STAGING_BUCKET}" \
  ORION_S3_ACCESS_KEY_ID_FILE="${WORK}/secrets/s3-access" \
  ORION_S3_SECRET_ACCESS_KEY_FILE="${WORK}/secrets/s3-secret" \
  ORION_DB_MAX_CONNECTIONS=2 \
  ORION_MIGRATION_TIMEOUT_SECONDS=60 \
  ORION_SHUTDOWN_TIMEOUT_SECONDS=10 \
  ORION_LOCK_KEY="staging-worker-${RUN_ID}" \
  "${SERVER_BIN}" > "${WORK}/server.log" 2>&1 &
UPSTREAM_PID=$!
healthy=""
for _ in $(seq 1 60); do
  if ORION_LISTEN=127.0.0.1:8080 "${SERVER_BIN}" health-check --ready >/dev/null 2>&1; then
    healthy=1
    break
  fi
  if ! kill -0 "${UPSTREAM_PID}" >/dev/null 2>&1; then
    break
  fi
  sleep 1
done
if [[ "${healthy}" != "1" ]]; then
  fail "staging server did not become ready"
fi

RUN_ID="${RUN_ID}" "${ROOT}/scripts/deploy/gen-test-ca.sh" \
  --output "${WORK}/cert" --ca-dir "${WORK}/ca" --days 1 \
  --name orion2.internal --ip "${LISTEN_IP}" >/dev/null
install -m 0644 "${WORK}/cert/server.crt" "${WORK}/secrets/orion_proxy_tls.crt"
install -m 0600 "${WORK}/cert/server.key" "${WORK}/secrets/orion_proxy_tls.key"
"${ROOT}/scripts/deploy/proxy-smoke.sh" preflight \
  --cert "${WORK}/secrets/orion_proxy_tls.crt" \
  --key "${WORK}/secrets/orion_proxy_tls.key" --ca "${WORK}/ca/ca.crt" \
  --fixture-ntp yes
NGINX_IMAGE="nginx:1.29.3-alpine@sha256:b3c656d55d7ad751196f21b7fd2e8d4da9cb430e32f646adcf92441b72f82b14"
timeout 30 docker run --detach --name "${CONTAINER}" --network host \
  --label "orion2.test.run_id=${RUN_ID}" --label "orion2.test.owner=pt01-03" \
  --env "ORION_PROXY_LISTEN=${LISTEN}" \
  --env ORION_PROXY_SERVER_NAME=orion2.internal \
  --env "ORION_PROXY_SOURCE_CIDR=${SOURCE_CIDR}" \
  --env ORION_PROXY_TLS_CERT_FILE=/run/secrets/orion_proxy_tls.crt \
  --env ORION_PROXY_TLS_KEY_FILE=/run/secrets/orion_proxy_tls.key \
  --volume "${WORK}/secrets:/run/secrets:ro" \
  --volume "${ROOT}/deploy/nginx.conf:/etc/nginx/templates/default.conf.template:ro" \
  "${NGINX_IMAGE}" >/dev/null
proxy_ready=""
for _ in $(seq 1 60); do
  if python3 - "${WORK}/ca/ca.crt" "${LISTEN_IP}" "${LISTEN_PORT}" "${WORK}/proxy-probe.err" >/dev/null 2>&1 <<'PY'
import socket
import ssl
import sys

err_path = sys.argv[4]
try:
    context = ssl.create_default_context(cafile=sys.argv[1])
    with socket.create_connection((sys.argv[2], int(sys.argv[3])), timeout=2) as connection:
        with context.wrap_socket(connection, server_hostname="orion2.internal") as client:
            client.sendall(b"GET /v1/health HTTP/1.1\r\nHost: orion2.internal\r\nConnection: close\r\n\r\n")
            response = client.recv(128)
    if not response.startswith(b"HTTP/1.1 200 "):
        status = response.split(b"\r\n", 1)[0].decode("ascii", errors="replace")
        with open(err_path, "w", encoding="utf-8") as fh:
            fh.write(f"unexpected HTTP status: {status!r}\n")
        raise SystemExit(1)
except Exception as err:
    with open(err_path, "w", encoding="utf-8") as fh:
        fh.write(f"{type(err).__name__}: {err}\n")
    raise SystemExit(1)
PY
  then
    rm -f -- "${WORK}/proxy-probe.err"
    proxy_ready=1
    break
  fi
  sleep 1
done
if [[ "${proxy_ready}" != "1" ]]; then
  printf 'staging proxy inspect: %s\n' "$(docker inspect --format '{{.State.Status}} exit={{.State.ExitCode}} err={{.State.Error}} net={{.HostConfig.NetworkMode}}' "${CONTAINER}" 2>&1 || true)" >&2
  printf 'staging proxy docker info: %s\n' "$(docker info --format 'security={{.SecurityOptions}} cgroup={{.CgroupDriver}}' 2>&1 || true)" >&2
  printf 'staging proxy probe error: %s\n' "$(cat "${WORK}/proxy-probe.err" 2>/dev/null || printf 'unavailable')" >&2
  printf 'staging proxy logs:\n' >&2
  docker logs --tail 25 "${CONTAINER}" >&2 || true
  fail "staging TLS proxy did not become ready"
fi

WORKER_ID="worker-${RUN_ID}"
HOSTNAME="staging-${RUN_ID}"
issue_token() {
  local name="$1" scope="$2" issuer="$3" audience="$4" ttl="$5" now="${6:-}"
  local extra=()
  if [[ -n "${now}" ]]; then
    extra=(--now "${now}")
  fi
  (
    exec 3> "${WORK}/secrets/${name}.token"
    "${ROOT}/scripts/deploy/issue-token.py" \
      --secret-file "${WORK}/secrets/jwt-hmac" \
      --issuer "${issuer}" --audience "${audience}" \
      --subject "${ORION_STAGING_WORKER_ID:-${WORKER_ID}}" --environment-id env01 --scope "${scope}" \
      --ttl-seconds "${ttl}" --key-id orion2-current --output-fd 3 "${extra[@]}"
  )
}
issue_token valid runner.connect https://orion2.internal/issuer orion.v1.server 300
if [[ "${MODE}" == "secure" ]]; then
  issue_token wrong-scope task.read https://orion2.internal/issuer orion.v1.server 300
  issue_token expired runner.connect https://orion2.internal/issuer orion.v1.server 1 "$(( $(date +%s) - 30 ))"
  issue_token wrong-trust runner.connect https://orion2.invalid/issuer orion.v1.server 300
  RUN_ID="${RUN_ID}" "${ROOT}/scripts/deploy/gen-test-ca.sh" \
    --output "${WORK}/wrong-cert" --ca-dir "${WORK}/wrong-ca" --days 1 \
    --name orion2.internal --ip "${LISTEN_IP}" >/dev/null
else
  issue_token task-write task.write https://orion2.internal/issuer orion.v1.server 300
  if [[ "${MODE}" == "retry-targets" || "${MODE}" == "sse" ]]; then
    issue_token task-read task.read https://orion2.internal/issuer orion.v1.server 300
    issue_token log-read log.read https://orion2.internal/issuer orion.v1.server 300
  fi
  if [[ "${MODE}" == "retry-targets" ]]; then
    issue_token wrong-scope task.read https://orion2.internal/issuer orion.v1.server 300
    issue_token expired task.write https://orion2.internal/issuer orion.v1.server 1 "$(( $(date +%s) - 30 ))"
  fi
fi

export ORION_STAGING_CONNECT_ADDR="${LISTEN}"
export ORION_STAGING_SERVER_NAME=orion2.internal
export ORION_STAGING_HTTP_URL="https://orion2.internal:${LISTEN_PORT}/v1/health"
export ORION_STAGING_WS_URL="wss://orion2.internal:${LISTEN_PORT}/v1/workers"
export ORION_STAGING_WORKER_ID="${WORKER_ID}"
export ORION_STAGING_HOSTNAME="${HOSTNAME}"
export ORION_STAGING_ENVIRONMENT_ID=env01
export ORION_STAGING_REQUEST_ID="req-${RUN_ID}"

check_log() {
  python3 - "$1" "$2" "${LISTEN_IP}" <<'PY'
from pathlib import Path
import sys

token = Path(sys.argv[1]).read_text(encoding="utf-8").strip()
text = Path(sys.argv[2]).read_text(encoding="utf-8", errors="replace")
if token and token in text:
    raise SystemExit("staging worker log contains a token")
if sys.argv[3] in text:
    raise SystemExit("staging worker log contains a private address")
if "Bearer " in text:
    raise SystemExit("staging worker log contains an authorization header")
if "orion2 staging protocol output" in text:
    raise SystemExit("staging worker log contains a payload")
PY
}

print_reconnect_diagnostics() {
  python3 - "$1" <<'PY'
from pathlib import Path
import re
import sys

try:
    lines = Path(sys.argv[1]).read_text(encoding="utf-8", errors="replace").splitlines()
except OSError:
    raise SystemExit("staging reconnect diagnostics unavailable")
pattern = re.compile(
    r"staging reconnect attempt=([1-5]) stage="
    r"(connect_or_upgrade|register_send|assignment|assignment_mismatch|attempt_timeout)"
)
matches = [match for line in lines if (match := pattern.fullmatch(line))]
for match in matches[-5:]:
    print(f"staging reconnect attempt={match.group(1)} stage={match.group(2)}")
PY
}

run_client() {
  local token="$1" ca="$2" log="$3" fd="${4:-3}" mode="${5:-${MODE}}" client_timeout="${6:-30}"
  [[ "${client_timeout}" =~ ^[0-9]+$ && "${client_timeout}" -ge 1 && "${client_timeout}" -le 120 ]] || fail "staging client timeout is invalid"
  if [[ "${mode}" == "protocol" && "$#" -lt 6 ]]; then
    client_timeout=90
  fi
  CLIENT_RC=0
  set +e
  if [[ "${fd}" == "3" ]]; then
    ORION_STAGING_CA_FILE="${ca}" ORION_STAGING_JWT_FD=3 \
      timeout "${client_timeout}" "${WORKER_BIN}" "${mode}" 3<"${token}" >"${log}" 2>&1
  else
    ORION_STAGING_CA_FILE="${ca}" ORION_STAGING_JWT_FD=0 \
      timeout "${client_timeout}" "${WORKER_BIN}" "${mode}" 0<"${token}" >"${log}" 2>&1
  fi
  CLIENT_RC=$?
  set -e
  check_log "${token}" "${log}"
}

expect_reject() {
  local label="$1" token="$2" ca="$3" fd="${4:-3}"
  run_client "${token}" "${ca}" "${WORK}/${label}.log" "${fd}"
  [[ "${CLIENT_RC}" == "1" ]] || fail "staging worker did not reject ${label} with a bounded client error"
  printf 'staging worker rejected: %s\n' "${label}"
}

create_task() {
  python3 - "${WORK}" "${LISTEN_IP}" "${LISTEN_PORT}" "${RUN_ID}" <<'PY'
import json
import os
from pathlib import Path
import re
import socket
import ssl
import sys

work, host, port, run_id = Path(sys.argv[1]), sys.argv[2], int(sys.argv[3]), sys.argv[4]
body = json.dumps({
    "namespace": "orion.v1",
    "version": 1,
    "environment_id": "env01",
    "targets": ["//app:server"],
}, separators=(",", ":")).encode()
token = (work / "secrets" / "task-write.token").read_text(encoding="utf-8").strip()
headers = {
    "Host": "orion2.internal",
    "Authorization": f"Bearer {token}",
    "X-Request-Id": os.environ["ORION_STAGING_REQUEST_ID"],
    "Idempotency-Key": f"idem-{os.environ['ORION_STAGING_REQUEST_ID']}",
    "Content-Type": "application/json",
    "Content-Length": str(len(body)),
    "Connection": "close",
}
request = "POST /v1/tasks HTTP/1.1\r\n" + "".join(
    f"{name}: {value}\r\n" for name, value in headers.items()
) + "\r\n"
context = ssl.create_default_context(cafile=work / "ca" / "ca.crt")
with socket.create_connection((host, port), timeout=5) as connection:
    with context.wrap_socket(connection, server_hostname="orion2.internal") as client:
        client.settimeout(5)
        client.sendall(request.encode("ascii") + body)
        response = b""
        while len(response) <= 65536:
            chunk = client.recv(4096)
            if not chunk:
                break
            response += chunk
if len(response) > 65536 or not response.startswith(b"HTTP/1.1 200 "):
    raise SystemExit("protocol task creation failed")
_, _, response_body = response.partition(b"\r\n\r\n")
document = json.loads(response_body)
if document.get("status") != "accepted":
    raise SystemExit("protocol task was not accepted")
for field in ("task_id", "attempt_id"):
    value = document.get(field, "")
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}", value) or ".." in value:
        raise SystemExit("protocol response ID is invalid")
    (work / field.replace("_", "-")).write_text(value, encoding="utf-8")
PY
}

if [[ "${MODE}" == "protocol" ]]; then
  create_task
  run_client "${WORK}/secrets/valid.token" "${WORK}/ca/ca.crt" "${WORK}/protocol.log" 3 protocol
  [[ "${CLIENT_RC}" == "0" ]] || fail "staging protocol client failed"
  python3 - "${WORK}/protocol.log" <<'PY'
from pathlib import Path
import sys
text = Path(sys.argv[1]).read_text(encoding="utf-8")
assert "staging-worker protocol ok version=" in text
PY
  ATTEMPT_ID="$(cat "${WORK}/attempt-id")"
  verified=""
  for _ in $(seq 1 60); do
    state="$(timeout 10 docker exec "orion2-${RUN_ID}-postgres-1" \
      psql -U orion2 -d "${STAGING_DB}" -tAc \
      "SELECT (SELECT status FROM build_attempts WHERE attempt_id = '${ATTEMPT_ID}') || '|' || (SELECT status FROM target_statuses WHERE attempt_id = '${ATTEMPT_ID}' AND target_path = '//app:server') || '|' || (SELECT latest_committed_sequence FROM build_log_cursors WHERE attempt_id = '${ATTEMPT_ID}') || '|' || (SELECT status FROM build_log_cursors WHERE attempt_id = '${ATTEMPT_ID}')")"
    if [[ "${state}" == "succeeded|success|1|complete" ]]; then
      verified=1
      break
    fi
    sleep 0.25
  done
  [[ "${verified}" == "1" ]] || fail "staging protocol DB state did not reach succeeded, target success, output one and complete"
  check_log "${WORK}/secrets/task-write.token" "${WORK}/server.log"
  printf 'staging worker protocol verified\n'
  printf 'staging worker protocol smoke ok\n'
  exit 0
fi

if [[ "${MODE}" == "retry-targets" ]]; then
  create_task
  TASK_ID="$(cat "${WORK}/task-id")"
  ORIGINAL_ATTEMPT_ID="$(cat "${WORK}/attempt-id")"
  "${ROOT}/scripts/test-infra/with-local-staging-source.sh" \
    --root "${ROOT}" --member scripts/deploy/local-staging-retry.py
  ORION_STAGING_TEST_RESULT=failed run_client \
    "${WORK}/secrets/valid.token" "${WORK}/ca/ca.crt" "${WORK}/retry-original.log" 3 protocol
  [[ "${CLIENT_RC}" == "0" ]] || fail "staging original failed-attempt client failed"
  "${ROOT}/scripts/deploy/local-staging-retry.py" verify-original \
    --work "${WORK}" --database "${STAGING_DB}" --bucket "${STAGING_BUCKET}" \
    --task "${TASK_ID}" --attempt "${ORIGINAL_ATTEMPT_ID}"
  ORION_STAGING_TEST_RESULT=success run_client \
    "${WORK}/secrets/valid.token" "${WORK}/ca/ca.crt" "${WORK}/retry-success.log" 3 protocol &
  CLIENT_PID=$!
  "${ROOT}/scripts/deploy/local-staging-retry.py" retry-and-verify \
    --work "${WORK}" --database "${STAGING_DB}" --bucket "${STAGING_BUCKET}" \
    --task "${TASK_ID}" --attempt "${ORIGINAL_ATTEMPT_ID}" \
    --host "${LISTEN_IP}" --port "${LISTEN_PORT}"
  wait "${CLIENT_PID}"
  CLIENT_RC=$?
  CLIENT_PID=""
  [[ "${CLIENT_RC}" == "0" ]] || fail "staging retry client failed"
  check_log "${WORK}/secrets/task-write.token" "${WORK}/server.log"
  printf 'staging worker retry=new-attempt original-log=preserved lease=distinct token-rejections=bounded targets=database-match\n'
  printf 'staging worker retry-targets smoke ok\n'
  exit 0
fi

if [[ "${MODE}" == "sse" ]]; then
  create_task
  ATTEMPT_ID="$(cat "${WORK}/attempt-id")"
  "${ROOT}/scripts/test-infra/with-local-staging-source.sh" \
    --root "${ROOT}" --member scripts/deploy/local-staging-sse.py
  ORION_STAGING_OUTPUT_COUNT=201 run_client \
    "${WORK}/secrets/valid.token" "${WORK}/ca/ca.crt" "${WORK}/sse.log" 3 protocol &
  CLIENT_PID=$!
  cursor_ready=""
  for _ in $(seq 1 80); do
    if [[ "$(timeout 10 docker exec "orion2-${RUN_ID}-postgres-1" \
      psql -U orion2 -d "${STAGING_DB}" -tAc \
      "SELECT count(*) FROM build_log_cursors WHERE attempt_id = '${ATTEMPT_ID}'")" == "1" ]]; then
      cursor_ready=1
      break
    fi
    kill -0 "${CLIENT_PID}" >/dev/null 2>&1 || break
    sleep 0.1
  done
  [[ "${cursor_ready}" == "1" ]] || fail "staging SSE log cursor was not initialized"
  "${ROOT}/scripts/deploy/local-staging-sse.py" \
    --work "${WORK}" --attempt "${ATTEMPT_ID}" \
    --host "${LISTEN_IP}" --port "${LISTEN_PORT}"
  wait "${CLIENT_PID}"
  CLIENT_RC=$?
  CLIENT_PID=""
  [[ "${CLIENT_RC}" == "0" ]] || fail "staging SSE producer failed"
  check_log "${WORK}/secrets/task-write.token" "${WORK}/server.log"
  printf 'staging worker sse pages=3 disconnect-resume=exact bounded=ok\n'
  printf 'staging worker sse smoke ok\n'
  exit 0
fi

if [[ "${MODE}" == "reconnect" ]]; then
  create_task
  ATTEMPT_ID="$(cat "${WORK}/attempt-id")"
  export ORION_STAGING_RECONNECT_MAX=5 ORION_STAGING_RECONNECT_DELAY_MS=2000
  ORION_STAGING_CA_FILE="${WORK}/ca/ca.crt" ORION_STAGING_JWT_FD=3 \
    timeout 120 "${WORKER_BIN}" reconnect 3<"${WORK}/secrets/valid.token" \
    >>"${WORK}/reconnect.log" 2>&1 &
  CLIENT_PID=$!
  running=""
  for _ in $(seq 1 80); do
    status="$(timeout 10 docker exec "orion2-${RUN_ID}-postgres-1" \
      psql -U orion2 -d "${STAGING_DB}" -tAc \
      "SELECT status FROM build_attempts WHERE attempt_id = '${ATTEMPT_ID}'")"
    if [[ "${status}" == "running" ]]; then
      running=1
      break
    fi
    if ! kill -0 "${CLIENT_PID}" >/dev/null 2>&1; then
      break
    fi
    sleep 0.25
  done
  [[ "${running}" == "1" ]] || fail "staging long task did not reach acknowledged running state"
  INITIAL_EXPIRY="$(timeout 10 docker exec "orion2-${RUN_ID}-postgres-1" \
    psql -U orion2 -d "${STAGING_DB}" -tAc \
    "SELECT expires_at FROM dispatch_leases WHERE attempt_id = '${ATTEMPT_ID}'")"
  LEASE_ID="$(timeout 10 docker exec "orion2-${RUN_ID}-postgres-1" \
    psql -U orion2 -d "${STAGING_DB}" -tAc \
    "SELECT lease_id FROM dispatch_leases WHERE attempt_id = '${ATTEMPT_ID}'")"
  [[ -n "${INITIAL_EXPIRY}" && -n "${LEASE_ID}" ]] || fail "initial lease was not recorded"

  sleep 12
  PING_EXPIRY="$(timeout 10 docker exec "orion2-${RUN_ID}-postgres-1" \
    psql -U orion2 -d "${STAGING_DB}" -tAc \
    "SELECT expires_at FROM dispatch_leases WHERE attempt_id = '${ATTEMPT_ID}'")"
  [[ "${PING_EXPIRY}" == "${INITIAL_EXPIRY}" ]] || fail "protocol Ping/Pong extended the business lease"
  printf 'staging worker heartbeat ping=unchanged\n'

  sleep 10
  EXTENDED="$(timeout 10 docker exec "orion2-${RUN_ID}-postgres-1" \
    psql -U orion2 -d "${STAGING_DB}" -tAc \
    "SELECT expires_at > '${INITIAL_EXPIRY}'::timestamptz FROM dispatch_leases WHERE attempt_id = '${ATTEMPT_ID}'")"
  [[ "${EXTENDED}" == "t" ]] || fail "business heartbeat did not extend the lease"
  printf 'staging worker heartbeat renewal=extended\n'

  sleep 3
  timeout 30 docker restart "${CONTAINER}" >/dev/null
  set +e
  wait "${CLIENT_PID}"
  CLIENT_RC=$?
  set -e
  CLIENT_PID=""
  check_log "${WORK}/secrets/valid.token" "${WORK}/reconnect.log"
  print_reconnect_diagnostics "${WORK}/reconnect.log"
  if [[ "${CLIENT_RC}" != "0" ]]; then
    fail "staging worker did not reconnect and complete within the configured limit"
  fi
  verified=""
  for _ in $(seq 1 60); do
    state="$(timeout 10 docker exec "orion2-${RUN_ID}-postgres-1" \
      psql -U orion2 -d "${STAGING_DB}" -tAc \
      "SELECT (SELECT status FROM build_attempts WHERE attempt_id = '${ATTEMPT_ID}') || '|' || (SELECT status FROM target_statuses WHERE attempt_id = '${ATTEMPT_ID}' AND target_path = '//app:server') || '|' || (SELECT latest_committed_sequence FROM build_log_cursors WHERE attempt_id = '${ATTEMPT_ID}') || '|' || (SELECT status FROM build_log_cursors WHERE attempt_id = '${ATTEMPT_ID}')")"
    if [[ "${state}" == "succeeded|success|1|complete" ]]; then
      verified=1
      break
    fi
    sleep 0.25
  done
  [[ "${verified}" == "1" ]] || fail "reconnected task did not complete with one lease and bounded output"
  LEASE_COUNTS="$(timeout 10 docker exec "orion2-${RUN_ID}-postgres-1" \
    psql -U orion2 -d "${STAGING_DB}" -tAc \
    "SELECT count(*) || '|' || count(*) FILTER (WHERE lease_id = '${LEASE_ID}') FROM dispatch_leases WHERE attempt_id = '${ATTEMPT_ID}'")"
  SESSION_COUNT="$(timeout 10 docker exec "orion2-${RUN_ID}-postgres-1" \
    psql -U orion2 -d "${STAGING_DB}" -tAc \
    "SELECT count(*) FROM worker_sessions WHERE environment_id = 'env01' AND worker_id = '${WORKER_ID}'")"
  [[ "${LEASE_COUNTS}" == "1|1" && "${SESSION_COUNT}" -gt 1 ]] || fail "reconnect duplicated the lease or did not create a replacement session"
  check_log "${WORK}/secrets/task-write.token" "${WORK}/server.log"
  printf 'staging worker reconnect lease=unique\n'
  printf 'staging worker reconnect smoke ok\n'
  exit 0
fi

if [[ "${MODE}" == "dependency-failure" ]]; then
  create_task
  ATTEMPT_ID="$(cat "${WORK}/attempt-id")"
  "${ROOT}/scripts/test-infra/with-local-staging-source.sh" \
    --root "${ROOT}" --member scripts/deploy/local-staging-recovery.py
  "${ROOT}/scripts/deploy/local-staging-recovery.py" \
    --work "${WORK}" --attempt "${ATTEMPT_ID}" --database "${STAGING_DB}" \
    --bucket "${STAGING_BUCKET}" --server-pid "${UPSTREAM_PID}" \
    --postgres-port "${POSTGRES_PORT}" --s3-endpoint "${RUSTFS_ENDPOINT}"
  if [[ -f "${WORK}/replacement-server.pid" ]]; then
    UPSTREAM_PID="$(cat "${WORK}/replacement-server.pid")"
  fi
  check_log "${WORK}/secrets/task-write.token" "${WORK}/server.log"
  printf 'staging worker dependency-failure smoke ok\n'
  exit 0
fi

if [[ "${MODE}" == "lease-recovery" ]]; then
  export ORION_STAGING_COMPLETION_GATE_FILE="${WORK}/complete-active"
  export ORION_STAGING_STALE_LEASE_ID="stale-lease-${RUN_ID}"
  export ORION_STAGING_REQUEST_ID="req-active-${RUN_ID}"
  create_task
  ACTIVE_ATTEMPT_ID="$(cat "${WORK}/attempt-id")"
  export ORION_STAGING_WORKER_ID="${WORKER_ID}"
  ORION_STAGING_RECONNECT_MAX=5 ORION_STAGING_RECONNECT_DELAY_MS=200 \
    run_client "${WORK}/secrets/valid.token" "${WORK}/ca/ca.crt" \
    "${WORK}/active-reconnect.log" 3 reconnect 120 &
  CLIENT_PID=$!
  ACTIVE_CLIENT_PID="${CLIENT_PID}"
  ACTIVE_LEASE_ID=""
  for _ in $(seq 1 200); do
    ACTIVE_LEASE_ID="$(timeout 10 docker exec "orion2-${RUN_ID}-postgres-1" \
      psql -U orion2 -d "${STAGING_DB}" -tAc \
      "SELECT (SELECT status || '|' || lease_id FROM dispatch_leases WHERE attempt_id = '${ACTIVE_ATTEMPT_ID}') || '|' || (SELECT count(*) FROM build_log_cursors WHERE attempt_id = '${ACTIVE_ATTEMPT_ID}')")"
    [[ "${ACTIVE_LEASE_ID}" == claimed\|*\|1 || "${ACTIVE_LEASE_ID}" == acked\|*\|1 ]] && break
    sleep 0.25
  done
  [[ "${ACTIVE_LEASE_ID}" == claimed\|*\|1 || "${ACTIVE_LEASE_ID}" == acked\|*\|1 ]] || fail "lease recovery did not claim and initialize the active attempt"
  ACTIVE_LEASE_ID="${ACTIVE_LEASE_ID#*|}"
  ACTIVE_LEASE_ID="${ACTIVE_LEASE_ID%|*}"
  export ORION_STAGING_WORKER_ID="worker-expired-${RUN_ID}"
  export ORION_STAGING_REQUEST_ID="req-expired-${RUN_ID}"
  export ORION_STAGING_EXPIRED_COMPLETION_GATE_FILE="${WORK}/reject-expired"
  export ORION_STAGING_REJECT_EXPIRED=1
  issue_token expired-claim runner.connect https://orion2.internal/issuer orion.v1.server 300
  create_task
  EXPIRED_ATTEMPT_ID="$(cat "${WORK}/attempt-id")"
  run_client "${WORK}/secrets/expired-claim.token" "${WORK}/ca/ca.crt" \
    "${WORK}/expired-claim.log" 3 reconnect &
  EXPIRED_CLIENT_PID=$!
  CLIENT_PID="${EXPIRED_CLIENT_PID}"
  EXPIRED_LEASE_ID=""
  for _ in $(seq 1 200); do
    EXPIRED_LEASE_ID="$(timeout 10 docker exec "orion2-${RUN_ID}-postgres-1" \
      psql -U orion2 -d "${STAGING_DB}" -tAc \
      "SELECT (SELECT status || '|' || lease_id FROM dispatch_leases WHERE attempt_id = '${EXPIRED_ATTEMPT_ID}') || '|' || (SELECT count(*) FROM build_log_cursors WHERE attempt_id = '${EXPIRED_ATTEMPT_ID}')")"
    [[ "${EXPIRED_LEASE_ID}" == claimed\|*\|1 || "${EXPIRED_LEASE_ID}" == acked\|*\|1 ]] && break
    if ! kill -0 "${EXPIRED_CLIENT_PID}" >/dev/null 2>&1; then
      wait "${EXPIRED_CLIENT_PID}" || true
      print_reconnect_diagnostics "${WORK}/expired-claim.log"
      check_log "${WORK}/secrets/expired-claim.token" "${WORK}/expired-claim.log"
      check_log "${WORK}/secrets/task-write.token" "${WORK}/server.log"
      fail "lease recovery expiring client exited before claim"
    fi
    sleep 0.25
  done
  [[ "${EXPIRED_LEASE_ID}" == claimed\|*\|1 || "${EXPIRED_LEASE_ID}" == acked\|*\|1 ]] || fail "lease recovery did not claim and initialize the expiring attempt"
  EXPIRED_LEASE_ID="${EXPIRED_LEASE_ID#*|}"
  EXPIRED_LEASE_ID="${EXPIRED_LEASE_ID%|*}"
  timeout 10 docker exec "orion2-${RUN_ID}-postgres-1" \
    psql -U orion2 -d "${STAGING_DB}" -v ON_ERROR_STOP=1 -c \
    "UPDATE dispatch_leases SET expires_at = now() - interval '1 second' WHERE lease_id = '${EXPIRED_LEASE_ID}'; \
     INSERT INTO worker_sessions (session_id, environment_id, worker_id, hostname, credential_id, status, last_seen_at, connected_at) \
     VALUES ('sess-fence-${RUN_ID}', 'env01', 'worker-fence', 'fixture-fence', 'credential-fence', 'connected', now(), now())" >/dev/null
  for _ in $(seq 1 100); do
    EXPIRED_STATE="$(timeout 10 docker exec "orion2-${RUN_ID}-postgres-1" \
      psql -U orion2 -d "${STAGING_DB}" -tAc \
      "SELECT status FROM dispatch_leases WHERE lease_id = '${EXPIRED_LEASE_ID}'")"
    [[ "${EXPIRED_STATE}" == "expired" ]] && break
    sleep 0.1
  done
  [[ "${EXPIRED_STATE}" == "expired" ]] || fail "lease recovery did not expire the expiring attempt"
  install -m 0600 /dev/null "${ORION_STAGING_EXPIRED_COMPLETION_GATE_FILE}"
  expired_rejected=""
  for _ in $(seq 1 200); do
    if python3 - "${WORK}/expired-claim.log" <<'PY'
from pathlib import Path
import sys
try:
    text = Path(sys.argv[1]).read_text(encoding="utf-8")
except OSError:
    raise SystemExit(1)
if "staging expired lease rejected" not in text:
    raise SystemExit(1)
PY
    then
      expired_rejected=1
      break
    fi
    if ! kill -0 "${EXPIRED_CLIENT_PID}" >/dev/null 2>&1; then
      wait "${EXPIRED_CLIENT_PID}" || true
      print_reconnect_diagnostics "${WORK}/expired-claim.log"
      check_log "${WORK}/secrets/expired-claim.token" "${WORK}/expired-claim.log"
      fail "lease recovery expired completion was not rejected"
    fi
    sleep 0.1
  done
  [[ "${expired_rejected}" == "1" ]] || fail "lease recovery expired completion rejection timed out"
  wait "${EXPIRED_CLIENT_PID}"
  CLIENT_PID=""
  unset ORION_STAGING_EXPIRED_COMPLETION_GATE_FILE ORION_STAGING_REJECT_EXPIRED
  printf 'local staging lease: expired-worker=stale_lease no-partial-completion\n'
  export ORION_STAGING_WORKER_ID="${WORKER_ID}"
  export ORION_STAGING_SHUTDOWN_TIMEOUT_SECONDS=2
  "${ROOT}/scripts/test-infra/with-local-staging-source.sh" \
    --root "${ROOT}" --member scripts/deploy/local-staging-lease.py
  "${ROOT}/scripts/deploy/local-staging-lease.py" restart \
    --work "${WORK}" --run-id "${RUN_ID}" --database "${STAGING_DB}" \
    --bucket "${STAGING_BUCKET}" --active-attempt "${ACTIVE_ATTEMPT_ID}" \
    --active-lease "${ACTIVE_LEASE_ID}" --expired-attempt "${EXPIRED_ATTEMPT_ID}" \
    --expired-lease "${EXPIRED_LEASE_ID}" --fence-session "sess-fence-${RUN_ID}" \
    --server-pid "${UPSTREAM_PID}" --server-bin "${SERVER_BIN}" \
    --s3-endpoint "${RUSTFS_ENDPOINT}" &
  RESTART_PID=$!
  wait "${RESTART_PID}"
  [[ -f "${WORK}/replacement-server.pid" ]] || fail "lease recovery replacement pid is missing"
  UPSTREAM_PID="$(cat "${WORK}/replacement-server.pid")"
  "${ROOT}/scripts/deploy/local-staging-lease.py" verify-stale \
    --work "${WORK}" --run-id "${RUN_ID}" --database "${STAGING_DB}" \
    --bucket "${STAGING_BUCKET}" --active-attempt "${ACTIVE_ATTEMPT_ID}" \
    --active-lease "${ACTIVE_LEASE_ID}" --expired-attempt "${EXPIRED_ATTEMPT_ID}" \
    --expired-lease "${EXPIRED_LEASE_ID}" --fence-session "sess-fence-${RUN_ID}" \
    --server-pid "${UPSTREAM_PID}" --server-bin "${SERVER_BIN}" \
    --s3-endpoint "${RUSTFS_ENDPOINT}"
  install -m 0600 /dev/null "${ORION_STAGING_COMPLETION_GATE_FILE}"
  set +e
  wait "${ACTIVE_CLIENT_PID}"
  CLIENT_RC=$?
  set -e
  CLIENT_PID=""
  [[ "${CLIENT_RC}" == "0" ]] || fail "lease recovery real WS client did not reconnect and complete"
  python3 - "${WORK}/active-reconnect.log" <<'PY'
from pathlib import Path
import sys
text = Path(sys.argv[1]).read_text(encoding="utf-8")
assert "staging stale lease rejected" in text
assert "staging-worker reconnect ok version=" in text
PY
  completed=""
  for _ in $(seq 1 80); do
    state="$(timeout 10 docker exec "orion2-${RUN_ID}-postgres-1" \
      psql -U orion2 -d "${STAGING_DB}" -tAc \
      "SELECT (SELECT status || '|' || (completed_at IS NOT NULL) FROM build_attempts WHERE attempt_id = '${ACTIVE_ATTEMPT_ID}') || '|' || (SELECT status || '|' || (completed_at IS NULL) FROM build_attempts WHERE attempt_id = '${EXPIRED_ATTEMPT_ID}') || '|' || (SELECT status FROM dispatch_leases WHERE lease_id = '${ACTIVE_LEASE_ID}') || '|' || (SELECT status FROM dispatch_leases WHERE lease_id = '${EXPIRED_LEASE_ID}') || '|' || (SELECT count(*) FROM dispatch_leases) || '|' || (SELECT status || '|' || latest_committed_sequence FROM build_log_cursors WHERE attempt_id = '${ACTIVE_ATTEMPT_ID}') || '|' || (SELECT count(*) FROM target_statuses WHERE attempt_id = '${ACTIVE_ATTEMPT_ID}' AND status = 'success')")"
    [[ "${state}" == "succeeded|true|pending|true|released|expired|2|complete|1|1" || "${state}" == "succeeded|true|failed|true|released|expired|2|complete|1|1" ]] && completed=1 && break
    sleep 0.25
  done
  [[ "${completed}" == "1" ]] || { printf 'lease recovery final state mismatch: %s\n' "${state:-unavailable}" >&2; fail "lease recovery final active/expired states are incorrect"; }
  printf 'local staging lease: active=recovered-complete expired=incomplete lease-rows=2\n'
  check_log "${WORK}/secrets/valid.token" "${WORK}/active-reconnect.log"
  check_log "${WORK}/secrets/expired-claim.token" "${WORK}/expired-claim.log"
  check_log "${WORK}/secrets/task-write.token" "${WORK}/server.log"
  printf 'staging worker lease-recovery smoke ok\n'
  exit 0
fi

if [[ "${MODE}" == "recovery" ]]; then
  create_task
  ATTEMPT_ID="$(cat "${WORK}/attempt-id")"
  export ORION_STAGING_RECONNECT_MAX=5 ORION_STAGING_RECONNECT_DELAY_MS=100
  ORION_STAGING_CA_FILE="${WORK}/ca/ca.crt" ORION_STAGING_JWT_FD=3 \
    timeout 120 "${WORKER_BIN}" reconnect 3<"${WORK}/secrets/valid.token" \
    >"${WORK}/recovery.log" 2>&1 &
  CLIENT_PID=$!
  running=""
  for _ in $(seq 1 80); do
    status="$(timeout 10 docker exec "orion2-${RUN_ID}-postgres-1" \
      psql -U orion2 -d "${STAGING_DB}" -tAc \
      "SELECT status FROM build_attempts WHERE attempt_id = '${ATTEMPT_ID}'")"
    if [[ "${status}" == "running" ]]; then
      running=1
      break
    fi
    if ! kill -0 "${CLIENT_PID}" >/dev/null 2>&1; then
      break
    fi
    sleep 0.25
  done
  [[ "${running}" == "1" ]] || fail "TTL task did not reach acknowledged running state"
  LEASE_ID="$(timeout 10 docker exec "orion2-${RUN_ID}-postgres-1" \
    psql -U orion2 -d "${STAGING_DB}" -tAc \
    "SELECT lease_id FROM dispatch_leases WHERE attempt_id = '${ATTEMPT_ID}'")"
  [[ -n "${LEASE_ID}" ]] || fail "TTL task lease was not recorded"

  sleep 5
  STOPPED="$(date +%s)"
  kill -TERM "${UPSTREAM_PID}"
  wait "${UPSTREAM_PID}"
  UPSTREAM_PID=""
  set +e
  wait "${CLIENT_PID}"
  CLIENT_RC=$?
  set -e
  CLIENT_PID=""
  check_log "${WORK}/secrets/valid.token" "${WORK}/recovery.log"
  [[ "${CLIENT_RC}" == "1" ]] || fail "TTL-stop client did not fail with a bounded reconnect error"
  ELAPSED="$(( $(date +%s) - STOPPED ))"
  if (( ELAPSED < 61 )); then
    sleep "$(( 61 - ELAPSED ))"
  fi

  env \
    ORION_LISTEN=127.0.0.1:8080 \
    ORION_DATABASE_URL_FILE="${WORK}/secrets/database-url" \
    ORION_JWT_HMAC_SECRET_FILE="${WORK}/secrets/jwt-hmac" \
    ORION_JWT_ISSUER=https://orion2.internal/issuer \
    ORION_JWT_AUDIENCE=orion.v1.server \
    ORION_JWT_CURRENT_KEY_ID=orion2-current \
    ORION_S3_ENDPOINT="${RUSTFS_ENDPOINT}" \
    ORION_S3_BUCKET="${STAGING_BUCKET}" \
    ORION_S3_ACCESS_KEY_ID_FILE="${WORK}/secrets/s3-access" \
    ORION_S3_SECRET_ACCESS_KEY_FILE="${WORK}/secrets/s3-secret" \
    ORION_DB_MAX_CONNECTIONS=2 \
    ORION_MIGRATION_TIMEOUT_SECONDS=60 \
    ORION_SHUTDOWN_TIMEOUT_SECONDS=10 \
    ORION_LOCK_KEY="staging-worker-${RUN_ID}" \
    "${SERVER_BIN}" >> "${WORK}/server.log" 2>&1 &
  UPSTREAM_PID=$!
  healthy=""
  for _ in $(seq 1 60); do
    if ORION_LISTEN=127.0.0.1:8080 "${SERVER_BIN}" health-check --ready >/dev/null 2>&1; then
      healthy=1
      break
    fi
    if ! kill -0 "${UPSTREAM_PID}" >/dev/null 2>&1; then
      break
    fi
    sleep 1
  done
  if [[ "${healthy}" != "1" ]]; then
    fail "TTL-stop server did not become ready after restart"
  fi
  run_client "${WORK}/secrets/valid.token" "${WORK}/ca/ca.crt" "${WORK}/ttl-recovery.log" 3 secure
  [[ "${CLIENT_RC}" == "0" ]] || fail "TTL-stop client did not reconnect after lease expiry"
  printf 'staging worker ttl reconnect ok\n'
  state="$(timeout 10 docker exec "orion2-${RUN_ID}-postgres-1" \
    psql -U orion2 -d "${STAGING_DB}" -tAc \
    "SELECT (SELECT status FROM dispatch_leases WHERE lease_id = '${LEASE_ID}') || '|' || (SELECT completed_at IS NULL FROM build_attempts WHERE attempt_id = '${ATTEMPT_ID}')")"
  if [[ "${state}" != "expired|true" ]]; then
    printf 'TTL recovery state: %s\n' "${state}" >&2
    fail "TTL-stop recovery forged completion for the expired attempt"
  fi
  check_log "${WORK}/secrets/valid.token" "${WORK}/ttl-recovery.log"
  check_log "${WORK}/secrets/task-write.token" "${WORK}/server.log"
  printf 'staging worker ttl no-forged-complete\n'
  printf 'staging worker recovery smoke ok\n'
  exit 0
fi

run_client "${WORK}/secrets/valid.token" "${WORK}/ca/ca.crt" "${WORK}/valid.log"
[[ "${CLIENT_RC}" == "0" ]] || fail "secure staging-worker connection failed"
python3 - "${WORK}/valid.log" <<'PY'
from pathlib import Path
import sys
text = Path(sys.argv[1]).read_text(encoding="utf-8")
assert "staging-worker secure ok version=" in text
PY
printf 'staging worker secure transport ok\n'
registered=""
for _ in $(seq 1 40); do
  count="$(timeout 10 docker exec "orion2-${RUN_ID}-postgres-1" \
    psql -U orion2 -d "${STAGING_DB}" -tAc \
    "SELECT count(*) FROM worker_sessions WHERE environment_id = 'env01' AND worker_id = '${WORKER_ID}' AND status = 'disconnected'")"
  if [[ "${count}" == "1" ]]; then
    registered=1
    break
  fi
  sleep 0.25
done
[[ "${registered}" == "1" ]] || fail "staging register was not persisted and disconnected exactly once"
printf 'staging worker registration verified\n'

expect_reject wrong-ca "${WORK}/secrets/valid.token" "${WORK}/wrong-ca/ca.crt"
expect_reject wrong-scope "${WORK}/secrets/wrong-scope.token" "${WORK}/ca/ca.crt"
expect_reject expired "${WORK}/secrets/expired.token" "${WORK}/ca/ca.crt"
expect_reject wrong-trust "${WORK}/secrets/wrong-trust.token" "${WORK}/ca/ca.crt"
chmod 0644 "${WORK}/secrets/valid.token"
expect_reject unprotected-fd "${WORK}/secrets/valid.token" "${WORK}/ca/ca.crt"
chmod 0600 "${WORK}/secrets/valid.token"
expect_reject invalid-fd "${WORK}/secrets/valid.token" "${WORK}/ca/ca.crt" 0
printf 'staging worker secure smoke ok\n'
