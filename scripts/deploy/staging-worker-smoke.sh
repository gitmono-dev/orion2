#!/usr/bin/env bash
set -euo pipefail
umask 077

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
MODE="${1:-}"
[[ "${MODE}" == "secure" ]] || { printf 'usage: staging-worker-smoke.sh secure\n' >&2; exit 2; }
[[ "${RUN_ID:-}" =~ ^[a-z0-9][a-z0-9-]{0,48}$ ]] || { printf 'RUN_ID is required and must be valid\n' >&2; exit 1; }
source "${ROOT}/scripts/test-infra/common.sh"
load_manifest
WORK="${MANIFEST_DIR}/staging-worker-${MODE}"
[[ ! -e "${WORK}" ]] || { printf 'staging worker work directory already exists\n' >&2; exit 1; }
mkdir -p "${WORK}/secrets" "${WORK}/ca"
CONTAINER="orion2-staging-proxy-${RUN_ID}"
UPSTREAM_PID=""
cleanup() {
  local result=$?
  trap - EXIT
  set +e
  docker rm -f "${CONTAINER}" >/dev/null 2>&1
  if [[ -n "${UPSTREAM_PID}" ]]; then
    kill "${UPSTREAM_PID}" >/dev/null 2>&1
    wait "${UPSTREAM_PID}" >/dev/null 2>&1
  fi
  rm -rf -- "${WORK}"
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

STAGING_DB="orion2_s_${RUN_ID//-/_}"
STAGING_BUCKET="orion2-s-${RUN_ID}"
python3 - "${WORK}" "${POSTGRES_PORT}" "${STAGING_DB}" <<'PY'
import os
from pathlib import Path
import secrets
import sys

work = Path(sys.argv[1])
pg_port, database = sys.argv[2:]
password = secrets.token_hex(24)
values = {
    "database-url": f"postgresql://orion2_staging:{password}@127.0.0.1:{pg_port}/{database}",
    "jwt-hmac": secrets.token_hex(48),
    "s3-access": f"orion2-staging-{os.environ['RUN_ID']}",
    "s3-secret": secrets.token_hex(32),
}
for name, value in values.items():
    path = work / "secrets" / name
    with open(path, "w", encoding="utf-8") as output:
        output.write(value)
    path.chmod(0o600)
sql = (
    f"CREATE ROLE orion2_staging LOGIN PASSWORD '{password}';\n"
    f'CREATE DATABASE "{database}" OWNER orion2_staging;\n'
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
  -e ORION_STORAGE_POLICY_NAME="orion2-${RUN_ID}-staging" \
  -e ORION_STORAGE_ENDPOINT=http://rustfs:9000 \
  "${STORAGE_CONTAINER}" /bin/sh /tmp/staging-bootstrap.sh
timeout 30 docker exec --user 0 "${STORAGE_CONTAINER}" /bin/sh -c \
  'rm -f /tmp/staging-admin-id /tmp/staging-admin-secret /tmp/staging-server-id /tmp/staging-server-secret /tmp/staging-bootstrap.sh'
chmod 0600 "${WORK}/secrets/s3-access" "${WORK}/secrets/s3-secret"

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
  tail -40 "${WORK}/server.log" >&2 || true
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
  if python3 - "${WORK}/ca/ca.crt" "${LISTEN_IP}" "${LISTEN_PORT}" >/dev/null 2>&1 <<'PY'
import socket
import ssl
import sys

context = ssl.create_default_context(cafile=sys.argv[1])
with socket.create_connection((sys.argv[2], int(sys.argv[3])), timeout=2) as connection:
    with context.wrap_socket(connection, server_hostname="orion2.internal") as client:
        client.sendall(b"GET /v1/health HTTP/1.1\r\nHost: orion2.internal\r\nConnection: close\r\n\r\n")
        response = client.recv(128)
if not response.startswith(b"HTTP/1.1 200 "):
    raise SystemExit(1)
PY
  then
    proxy_ready=1
    break
  fi
  sleep 1
done
[[ "${proxy_ready}" == "1" ]] || fail "staging TLS proxy did not become ready"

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
      --subject "${WORKER_ID}" --environment-id env01 --scope "${scope}" \
      --ttl-seconds "${ttl}" --key-id orion2-current --output-fd 3 "${extra[@]}"
  )
}
issue_token valid runner.connect https://orion2.internal/issuer orion.v1.server 300
issue_token wrong-scope task.read https://orion2.internal/issuer orion.v1.server 300
issue_token expired runner.connect https://orion2.internal/issuer orion.v1.server 1 "$(( $(date +%s) - 30 ))"
issue_token wrong-trust runner.connect https://orion2.invalid/issuer orion.v1.server 300
RUN_ID="${RUN_ID}" "${ROOT}/scripts/deploy/gen-test-ca.sh" \
  --output "${WORK}/wrong-cert" --ca-dir "${WORK}/wrong-ca" --days 1 \
  --name orion2.internal --ip "${LISTEN_IP}" >/dev/null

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
PY
}

run_client() {
  local token="$1" ca="$2" log="$3" fd="${4:-3}"
  CLIENT_RC=0
  set +e
  if [[ "${fd}" == "3" ]]; then
    ORION_STAGING_CA_FILE="${ca}" ORION_STAGING_JWT_FD=3 \
      timeout 30 "${WORKER_BIN}" secure 3<"${token}" >"${log}" 2>&1
  else
    ORION_STAGING_CA_FILE="${ca}" ORION_STAGING_JWT_FD=0 \
      timeout 30 "${WORKER_BIN}" secure 0<"${token}" >"${log}" 2>&1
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
