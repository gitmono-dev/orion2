#!/usr/bin/env bash
set -euo pipefail
umask 077

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
NGINX_IMAGE="nginx:1.29.3-alpine@sha256:b3c656d55d7ad751196f21b7fd2e8d4da9cb430e32f646adcf92441b72f82b14"
MODE="${1:-forwarding}"
if [[ "$#" -gt 0 ]]; then
  shift
fi

fail() {
  printf '%s\n' "$1" >&2
  exit 1
}

check_owned_file() {
  local path="$1" kind="$2" mode owner
  [[ -n "${path}" && -f "${path}" && ! -L "${path}" ]] || fail "${kind} must be a regular non-symlink file"
  owner="$(stat -c '%u' "${path}")"
  [[ "${owner}" == "0" || "${owner}" == "$(id -u)" ]] || fail "${kind} owner is not approved"
  mode="$(stat -c '%a' "${path}")"
  if [[ "${kind}" == "private key" ]]; then
    [[ "${mode}" == "400" || "${mode}" == "600" ]] || fail "private key permissions must be 0400 or 0600"
  else
    [[ "${mode}" == "400" || "${mode}" == "444" || "${mode}" == "600" || "${mode}" == "644" ]] || fail "certificate permissions are not approved"
  fi
}

preflight() {
  local cert="" key="" ca="" fixture_ntp="" cert_public key_public ntp_status
  while [[ "$#" -gt 0 ]]; do
    case "$1" in
      --cert)
        cert="${2:-}"
        shift 2
        ;;
      --key)
        key="${2:-}"
        shift 2
        ;;
      --ca)
        ca="${2:-}"
        shift 2
        ;;
      --fixture-ntp)
        fixture_ntp="${2:-}"
        shift 2
        ;;
      *)
        fail "unknown preflight argument: $1"
        ;;
    esac
  done
  check_owned_file "${cert}" "certificate"
  check_owned_file "${key}" "private key"
  if [[ -n "${ca}" ]]; then
    check_owned_file "${ca}" "CA certificate"
    timeout 10 openssl verify -CAfile "${ca}" "${cert}" >/dev/null
  fi
  timeout 10 openssl x509 -in "${cert}" -noout -checkend 0 >/dev/null || fail "certificate is expired"
  cert_public="$(openssl x509 -in "${cert}" -noout -pubkey | sha256sum)"
  key_public="$(openssl pkey -in "${key}" -pubout 2>/dev/null | sha256sum)"
  [[ "${cert_public}" == "${key_public}" ]] || fail "certificate and private key do not match"
  if [[ -n "${fixture_ntp}" ]]; then
    [[ "${fixture_ntp}" == "yes" || "${fixture_ntp}" == "no" ]] || fail "fixture NTP value must be yes or no"
    ntp_status="${fixture_ntp}"
  else
    ntp_status="$(timeout 5 timedatectl show --property=NTPSynchronized --value 2>/dev/null || true)"
  fi
  [[ "${ntp_status}" == "yes" ]] || fail "NTP is not synchronized"
}

https_request() {
  local ca="$1" server_name="$2" host_header="$3"
  python3 - "${ca}" "${server_name}" "${host_header}" <<'PY'
import hashlib
import socket
import ssl
import sys

ca, server_name, host_header = sys.argv[1:]
context = ssl.create_default_context(cafile=ca)
try:
    with socket.create_connection(("192.168.1.30", 8081), timeout=3) as connection:
        with context.wrap_socket(connection, server_hostname=server_name) as client:
            client.settimeout(3)
            certificate = client.getpeercert(binary_form=True)
            request = (
                f"GET /v1/health HTTP/1.1\r\nHost: {host_header}\r\n"
                "Connection: close\r\n\r\n"
            )
            client.sendall(request.encode("ascii"))
            response = b""
            while len(response) < 65536:
                chunk = client.recv(4096)
                if not chunk:
                    break
                response += chunk
                if b"\r\n\r\n" in response:
                    break
    if not response:
        print("0 -")
    else:
        status = int(response.split(b" ", 2)[1])
        print(status, hashlib.sha256(certificate).hexdigest())
except (OSError, ssl.SSLError, ValueError) as error:
    print(f"TLS request failed: {type(error).__name__}: {error}", file=sys.stderr)
    raise SystemExit(1)
PY
}

wait_for_status() {
  local expected="$1" output status
  for _ in $(seq 1 40); do
    if output="$(https_request "${WORK}/ca/ca.crt" orion2.internal orion2.internal)"; then
      status="${output%% *}"
      if [[ "${status}" == "${expected}" ]]; then
        return 0
      fi
    fi
    sleep 1
  done
  printf 'last proxy response: %s\n' "${output:-unavailable}" >&2
  docker logs --tail 20 "${CONTAINER}" >&2 || true
  fail "proxy did not return expected HTTP ${expected}"
}

start_proxy() {
  local source_cidr="$1"
  timeout 30 docker run --detach --name "${CONTAINER}" --network host \
    --label "orion2.test.run_id=${RUN_ID}" --label "orion2.test.owner=pt01-03" \
    --env "ORION_PROXY_LISTEN=192.168.1.30:8081" \
    --env "ORION_PROXY_SERVER_NAME=orion2.internal" \
    --env "ORION_PROXY_SOURCE_CIDR=${source_cidr}" \
    --env "ORION_PROXY_TLS_CERT_FILE=/run/secrets/orion_proxy_tls.crt" \
    --env "ORION_PROXY_TLS_KEY_FILE=/run/secrets/orion_proxy_tls.key" \
    --volume "${WORK}/secrets:/run/secrets:ro" \
    --volume "${ROOT}/deploy/nginx.conf:/etc/nginx/templates/default.conf.template:ro" \
    "${NGINX_IMAGE}" >/dev/null
}

cleanup() {
  local result=$?
  trap - EXIT
  set +e
  if [[ -n "${CONTAINER:-}" ]]; then
    docker rm -f "${CONTAINER}" >/dev/null 2>&1
  fi
  if [[ -n "${UPSTREAM_PID:-}" ]]; then
    kill "${UPSTREAM_PID}" >/dev/null 2>&1
    wait "${UPSTREAM_PID}" >/dev/null 2>&1
  fi
  if [[ -n "${WORK:-}" && -d "${WORK}" ]]; then
    rm -rf -- "${WORK}"
  fi
  exit "${result}"
}

case "${MODE}" in
  preflight)
    preflight "$@"
    ;;
  tls)
    [[ "$#" -eq 0 ]] || fail "usage: proxy-smoke.sh tls"
    [[ "${RUN_ID:-}" =~ ^[a-z0-9][a-z0-9-]{0,48}$ ]] || fail "RUN_ID is required and must be valid"
    MANIFEST_DIR="${ROOT}/.tmp/test-infra/${RUN_ID}"
    [[ -f "${MANIFEST_DIR}/endpoints.json" ]] || fail "test infrastructure manifest is missing"
    WORK="${MANIFEST_DIR}/proxy-tls"
    [[ ! -e "${WORK}" ]] || fail "proxy TLS work directory already exists"
    mkdir -p "${WORK}/secrets" "${WORK}/ca"
    CONTAINER="orion2-tls-${RUN_ID}"
    UPSTREAM_PID=""
    trap cleanup EXIT
    [[ -z "$(docker ps -aq --filter "name=^/${CONTAINER}$")" ]] || fail "proxy container already exists"
    python3 - <<'PY'
import socket
for address, port in (("127.0.0.1", 8080), ("192.168.1.30", 8081)):
    sock = socket.socket()
    try:
        sock.bind((address, port))
    finally:
        sock.close()
PY
    RUN_ID="${RUN_ID}" "${ROOT}/scripts/deploy/gen-test-ca.sh" \
      --output "${WORK}/cert-one" --ca-dir "${WORK}/ca" --days 1 \
      --name orion2.internal --ip 192.168.1.30 >/dev/null
    install -m 0644 "${WORK}/cert-one/server.crt" "${WORK}/secrets/orion_proxy_tls.crt"
    install -m 0600 "${WORK}/cert-one/server.key" "${WORK}/secrets/orion_proxy_tls.key"
    preflight --cert "${WORK}/secrets/orion_proxy_tls.crt" \
      --key "${WORK}/secrets/orion_proxy_tls.key" --ca "${WORK}/ca/ca.crt"
    python3 - <<'PY' &
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        status = 200 if self.path == "/v1/health" else 404
        self.send_response(status)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def log_message(self, *args):
        pass

ThreadingHTTPServer(("127.0.0.1", 8080), Handler).serve_forever()
PY
    UPSTREAM_PID=$!
    start_proxy "192.0.2.0/24"
    wait_for_status 403
    timeout 30 docker rm -f "${CONTAINER}" >/dev/null
    start_proxy "192.168.1.0/24"
    wait_for_status 200
    rejected="$(https_request "${WORK}/ca/ca.crt" orion2.internal invalid.internal)"
    [[ "${rejected%% *}" == "0" ]] || fail "invalid Host was not rejected"
    RUN_ID="${RUN_ID}" "${ROOT}/scripts/deploy/gen-test-ca.sh" \
      --output "${WORK}/cert-two" --ca-dir "${WORK}/ca" --days 1 \
      --name orion2.internal --ip 192.168.1.30 >/dev/null
    install -m 0644 "${WORK}/cert-two/server.crt" "${WORK}/secrets/orion_proxy_tls.crt"
    install -m 0600 "${WORK}/cert-two/server.key" "${WORK}/secrets/orion_proxy_tls.key"
    preflight --cert "${WORK}/secrets/orion_proxy_tls.crt" \
      --key "${WORK}/secrets/orion_proxy_tls.key" --ca "${WORK}/ca/ca.crt"
    expected="$(openssl x509 -in "${WORK}/secrets/orion_proxy_tls.crt" -outform der | sha256sum)"
    expected="${expected%% *}"
    timeout 30 docker restart "${CONTAINER}" >/dev/null
    rotated=""
    for _ in $(seq 1 40); do
      if current="$(https_request "${WORK}/ca/ca.crt" orion2.internal orion2.internal)"; then
        if [[ "${current%% *}" == "200" && "${current##* }" == "${expected}" ]]; then
          rotated=1
          break
        fi
      fi
      sleep 1
    done
    [[ "${rotated}" == "1" ]] || fail "proxy did not present the rotated certificate"
    printf 'proxy tls ok\n'
    ;;
  forwarding)
    [[ "$#" -eq 0 ]] || fail "usage: proxy-smoke.sh forwarding"
    [[ "${RUN_ID:-}" =~ ^[a-z0-9][a-z0-9-]{0,48}$ ]] || fail "RUN_ID is required and must be valid"
    source "${ROOT}/scripts/test-infra/common.sh"
    load_manifest
    MANIFEST_DIR="${ROOT}/.tmp/test-infra/${RUN_ID}"
    WORK="${MANIFEST_DIR}/forwarding"
    [[ ! -e "${WORK}" ]] || fail "forwarding work directory already exists"
    mkdir -p "${WORK}/secrets" "${WORK}/ca"
    CONTAINER="orion2-forwarding-${RUN_ID}"
    UPSTREAM_PID=""
    trap cleanup EXIT
    [[ -z "$(docker ps -aq --filter "name=^/${CONTAINER}$")" ]] || fail "proxy container already exists"
    python3 - "${WORK}" "${POSTGRES_PORT}" "${ORION_TEST_PG_DB}" <<'PY'
import os
from pathlib import Path
import secrets
import sys

work = Path(sys.argv[1])
pg_port, database = sys.argv[2:]
password = secrets.token_hex(24)
values = {
    "database-url": f"postgresql://orion2_forwarding:{password}@127.0.0.1:{pg_port}/{database}",
    "jwt-hmac": secrets.token_hex(48),
    "s3-access": f"orion2-forwarding-{os.environ['RUN_ID']}",
    "s3-secret": secrets.token_hex(32),
}
for name, value in values.items():
    path = work / "secrets" / name
    with open(path, "w", encoding="utf-8") as output:
        output.write(value)
    path.chmod(0o600)
sql = (
    f"CREATE ROLE orion2_forwarding LOGIN PASSWORD '{password}';\n"
    f'GRANT CONNECT ON DATABASE "{database}" TO orion2_forwarding;\n'
    "GRANT USAGE, CREATE ON SCHEMA public TO orion2_forwarding;\n"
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
      'umask 077; printf "%s" "${ORION_TEST_S3_ACCESS_KEY_ID}" > /tmp/prd54-admin-id; printf "%s" "${ORION_TEST_S3_SECRET_ACCESS_KEY}" > /tmp/prd54-admin-secret'
    chmod 0644 "${WORK}/secrets/s3-access" "${WORK}/secrets/s3-secret"
    timeout 30 docker cp "${WORK}/secrets/s3-access" "${STORAGE_CONTAINER}:/tmp/prd54-server-id" >/dev/null
    timeout 30 docker cp "${WORK}/secrets/s3-secret" "${STORAGE_CONTAINER}:/tmp/prd54-server-secret" >/dev/null
    timeout 30 docker cp "${ROOT}/scripts/deploy/bootstrap-storage.sh" "${STORAGE_CONTAINER}:/tmp/prd54-bootstrap.sh" >/dev/null
    timeout 180 docker exec \
      -e ORION_STORAGE_ADMIN_ACCESS_KEY_FILE=/tmp/prd54-admin-id \
      -e ORION_STORAGE_ADMIN_SECRET_KEY_FILE=/tmp/prd54-admin-secret \
      -e ORION_STORAGE_SERVER_ACCESS_KEY_FILE=/tmp/prd54-server-id \
      -e ORION_STORAGE_SERVER_SECRET_KEY_FILE=/tmp/prd54-server-secret \
      -e ORION_STORAGE_BUCKET="${ORION_TEST_S3_BUCKET}" \
      -e ORION_STORAGE_POLICY_NAME="orion2-${RUN_ID}-server" \
      -e ORION_STORAGE_ENDPOINT=http://rustfs:9000 \
      "${STORAGE_CONTAINER}" /bin/sh /tmp/prd54-bootstrap.sh
    timeout 30 docker exec --user 0 "${STORAGE_CONTAINER}" /bin/sh -c \
      'rm -f /tmp/prd54-admin-id /tmp/prd54-admin-secret /tmp/prd54-server-id /tmp/prd54-server-secret /tmp/prd54-bootstrap.sh'
    cargo build -p orion-server
    env \
      ORION_LISTEN=127.0.0.1:8080 \
      ORION_DATABASE_URL_FILE="${WORK}/secrets/database-url" \
      ORION_JWT_HMAC_SECRET_FILE="${WORK}/secrets/jwt-hmac" \
      ORION_JWT_ISSUER=https://orion2.internal/issuer \
      ORION_JWT_AUDIENCE=orion.v1.server \
      ORION_JWT_CURRENT_KEY_ID=orion2-current \
      ORION_S3_ENDPOINT="${RUSTFS_ENDPOINT}" \
      ORION_S3_BUCKET="${ORION_TEST_S3_BUCKET}" \
      ORION_S3_ACCESS_KEY_ID_FILE="${WORK}/secrets/s3-access" \
      ORION_S3_SECRET_ACCESS_KEY_FILE="${WORK}/secrets/s3-secret" \
      ORION_DB_MAX_CONNECTIONS=2 \
      ORION_MIGRATION_TIMEOUT_SECONDS=60 \
      ORION_SHUTDOWN_TIMEOUT_SECONDS=10 \
      ORION_LOCK_KEY="prd54-${RUN_ID}" \
      "${ROOT}/target/debug/orion-server" > "${WORK}/server.log" 2>&1 &
    UPSTREAM_PID=$!
    healthy=""
    for _ in $(seq 1 60); do
      if ORION_LISTEN=127.0.0.1:8080 "${ROOT}/target/debug/orion-server" health-check >/dev/null 2>&1; then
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
      fail "orion-server did not become healthy"
    fi
    ORION_LISTEN=127.0.0.1:8080 "${ROOT}/target/debug/orion-server" \
      health-check --ready >/dev/null 2>&1 || fail "orion-server did not become ready"
    RUN_ID="${RUN_ID}" "${ROOT}/scripts/deploy/gen-test-ca.sh" \
      --output "${WORK}/cert" --ca-dir "${WORK}/ca" --days 1 \
      --name orion2.internal --ip 192.168.1.30 >/dev/null
    install -m 0644 "${WORK}/cert/server.crt" "${WORK}/secrets/orion_proxy_tls.crt"
    install -m 0600 "${WORK}/cert/server.key" "${WORK}/secrets/orion_proxy_tls.key"
    preflight --cert "${WORK}/secrets/orion_proxy_tls.crt" \
      --key "${WORK}/secrets/orion_proxy_tls.key" --ca "${WORK}/ca/ca.crt"
    start_proxy "192.168.1.0/24"
    wait_for_status 200
    exec 3> "${WORK}/task-write.token"
    "${ROOT}/scripts/deploy/issue-token.py" \
      --secret-file "${WORK}/secrets/jwt-hmac" \
      --issuer https://orion2.internal/issuer --audience orion.v1.server \
      --subject service01 --environment-id env01 --scope task.write \
      --ttl-seconds 900 --key-id orion2-current --output-fd 3
    exec 3>&-
    exec 4> "${WORK}/log-read.token"
    "${ROOT}/scripts/deploy/issue-token.py" \
      --secret-file "${WORK}/secrets/jwt-hmac" \
      --issuer https://orion2.internal/issuer --audience orion.v1.server \
      --subject service01 --environment-id env01 --scope log.read \
      --ttl-seconds 900 --key-id orion2-current --output-fd 4
    exec 4>&-
    exec 5> "${WORK}/runner-connect.token"
    "${ROOT}/scripts/deploy/issue-token.py" \
      --secret-file "${WORK}/secrets/jwt-hmac" \
      --issuer https://orion2.internal/issuer --audience orion.v1.server \
      --subject worker01 --environment-id env01 --scope runner.connect \
      --ttl-seconds 900 --key-id orion2-current --output-fd 5
    exec 5>&-
    python3 - "${WORK}" <<'PY'
import base64
import json
import os
from pathlib import Path
import socket
import ssl
import sys

work = Path(sys.argv[1])
context = ssl.create_default_context(cafile=work / "ca" / "ca.crt")


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def token(name):
    return (work / name).read_text(encoding="utf-8").strip()


def request(method, path, headers, body=b""):
    with socket.create_connection(("192.168.1.30", 8081), timeout=5) as connection:
        with context.wrap_socket(connection, server_hostname="orion2.internal") as client:
            client.settimeout(5)
            request_headers = {"Host": "orion2.internal", "Connection": "close", **headers}
            if body and "Content-Length" not in request_headers:
                request_headers["Content-Length"] = str(len(body))
            lines = [f"{method} {path} HTTP/1.1"]
            lines.extend(f"{name}: {value}" for name, value in request_headers.items())
            client.sendall(("\r\n".join(lines) + "\r\n\r\n").encode("ascii") + body)
            response = b""
            while b"\r\n\r\n" not in response:
                chunk = client.recv(4096)
                if not chunk:
                    break
                response += chunk
                if len(response) > 1048576:
                    raise SystemExit("proxy response headers exceeded the test bound")
            head, _, response_body = response.partition(b"\r\n\r\n")
            require(head, "proxy returned no response")
            status = int(head.split(b"\r\n", 1)[0].split(b" ", 2)[1])
            response_headers = {}
            for line in head.split(b"\r\n")[1:]:
                name, _, value = line.partition(b":")
                response_headers[name.strip().lower().decode("ascii")] = value.strip().decode("ascii")
            if status == 101 or path.endswith("/logs"):
                return status, response_headers, response_body
            length = int(response_headers.get("content-length", "0"))
            while len(response_body) < length:
                chunk = client.recv(4096)
                if not chunk:
                    break
                response_body += chunk
            require(len(response_body) == length, "proxy response body was truncated")
            return status, response_headers, response_body


status, _, _ = request("GET", "/v1/ready", {})
require(status == 404, f"proxy exposed internal readiness: HTTP {status}")

body = json.dumps({
    "namespace": "orion.v1",
    "version": 1,
    "environment_id": "env01",
    "targets": ["//app:server"],
}, separators=(",", ":")).encode()
status, _, response_body = request("POST", "/v1/tasks", {
    "Authorization": f"Bearer {token('task-write.token')}",
    "X-Request-Id": "req54a",
    "Idempotency-Key": "idem54a",
    "Content-Type": "application/json",
}, body)
require(status == 200, f"authorized task creation returned HTTP {status}")
attempt = json.loads(response_body)["attempt_id"]
status, _, _ = request("GET", f"/v1/attempts/{attempt}/logs", {
    "Authorization": f"Bearer {token('log-read.token')}",
    "X-Request-Id": "req54b",
    "Last-Event-ID": "not-a-cursor",
})
require(status == 400, f"Last-Event-ID was not forwarded: HTTP {status}")
key = base64.b64encode(os.urandom(16)).decode("ascii")
status, headers, _ = request("GET", "/v1/workers", {
    "Authorization": f"Bearer {token('runner-connect.token')}",
    "X-Request-Id": "req54c",
    "Upgrade": "websocket",
    "Connection": "Upgrade",
    "Sec-WebSocket-Key": key,
    "Sec-WebSocket-Version": "13",
})
require(status == 101, f"WebSocket upgrade returned HTTP {status}")
require(headers.get("upgrade", "").lower() == "websocket", "WebSocket Upgrade response is invalid")
PY
    python3 - "${WORK}" "${CONTAINER}" <<'PY'
from pathlib import Path
import subprocess
import sys
from urllib.parse import urlsplit

work, container = Path(sys.argv[1]), sys.argv[2]
logs = (work / "server.log").read_bytes()
result = subprocess.run(["docker", "logs", container], capture_output=True, check=True)
logs += result.stdout + result.stderr
secrets = [
    (work / "task-write.token").read_bytes().strip(),
    (work / "log-read.token").read_bytes().strip(),
    (work / "runner-connect.token").read_bytes().strip(),
    (work / "secrets" / "jwt-hmac").read_bytes().strip(),
    (work / "secrets" / "s3-secret").read_bytes().strip(),
]
database_url = (work / "secrets" / "database-url").read_text(encoding="utf-8")
password = urlsplit(database_url).password
if password:
    secrets.append(password.encode())
for value in secrets:
    if value and value in logs:
        raise SystemExit("secret value was found in proxy or server logs")
PY
    printf 'proxy forwarding ok\n'
    ;;
  *)
    fail "usage: proxy-smoke.sh [forwarding] | tls | preflight --cert FILE --key FILE [--ca FILE] [--fixture-ntp yes|no]"
    ;;
esac
