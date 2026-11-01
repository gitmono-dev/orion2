#!/usr/bin/env bash
set -euo pipefail
umask 077

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
NGINX_IMAGE="nginx:1.29.3-alpine@sha256:b3c656d55d7ad751196f21b7fd2e8d4da9cb430e32f646adcf92441b72f82b14"
MODE="${1:-}"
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
  *)
    fail "usage: proxy-smoke.sh preflight --cert FILE --key FILE [--ca FILE] [--fixture-ntp yes|no] | tls"
    ;;
esac
