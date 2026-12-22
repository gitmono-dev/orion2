#!/usr/bin/env bash
set -euo pipefail
umask 077

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
OUTPUT=""
CA_DIR=""
DAYS=1
NAME=orion2.internal
IP=192.168.1.30

fail() {
  printf '%s\n' "$1" >&2
  exit 1
}

while [[ "$#" -gt 0 ]]; do
  case "$1" in
    --output)
      OUTPUT="${2:-}"
      shift 2
      ;;
    --ca-dir)
      CA_DIR="${2:-}"
      shift 2
      ;;
    --days)
      DAYS="${2:-}"
      shift 2
      ;;
    --name)
      NAME="${2:-}"
      shift 2
      ;;
    --ip)
      IP="${2:-}"
      shift 2
      ;;
    *)
      fail "usage: gen-test-ca.sh --output DIR [--ca-dir DIR] [--days N] [--name DNS] [--ip ADDRESS]"
      ;;
  esac
done

[[ "${RUN_ID:-}" =~ ^[a-z0-9][a-z0-9-]{0,48}$ ]] || fail "RUN_ID is required and must be valid"
[[ "${OUTPUT}" == /* ]] || fail "--output must be an absolute RUN_ID directory"
[[ "${DAYS}" =~ ^[0-9]+$ ]] && (( DAYS <= 3650 )) || fail "--days must be 0..3650"
[[ "${NAME}" =~ ^[A-Za-z0-9][A-Za-z0-9.-]*[A-Za-z0-9]$ ]] || fail "--name is invalid"
python3 - "${IP}" <<'PY'
import ipaddress
import sys
address = ipaddress.ip_address(sys.argv[1])
if not address.is_private or address.is_unspecified or address.is_multicast:
    raise SystemExit("test certificate IP must be a unicast private address")
PY

[[ -z "${CA_DIR}" ]] && CA_DIR="${OUTPUT}/ca"
[[ "${CA_DIR}" == /* ]] || fail "--ca-dir must be an absolute RUN_ID directory"
[[ ! -e "${OUTPUT}" ]] || fail "output directory already exists"
mkdir -p "${OUTPUT}" "${CA_DIR}"
OUTPUT="$(realpath "${OUTPUT}")"
CA_DIR="$(realpath "${CA_DIR}")"
for directory in "${OUTPUT}" "${CA_DIR}"; do
  case "${directory}" in
    "${ROOT}/.tmp/test-infra/${RUN_ID}/"*) ;;
    "${ROOT}/target/tmp/${RUN_ID}/"*) ;;
    *) fail "certificate output must remain inside the current RUN_ID" ;;
  esac
done

if [[ -e "${CA_DIR}/ca.crt" || -e "${CA_DIR}/ca.key" ]]; then
  [[ -f "${CA_DIR}/ca.crt" && -f "${CA_DIR}/ca.key" ]] || fail "CA files are incomplete"
  [[ ! -L "${CA_DIR}/ca.crt" && ! -L "${CA_DIR}/ca.key" ]] || fail "CA files must not be symlinks"
else
  timeout 30 openssl req -x509 -newkey rsa:2048 -sha256 -nodes \
    -keyout "${CA_DIR}/ca.key" -out "${CA_DIR}/ca.crt" -days 7300 \
    -subj "/CN=orion2 RUN_ID test CA" \
    -addext "basicConstraints=critical,CA:TRUE" \
    -addext "keyUsage=critical,keyCertSign,cRLSign" \
    -addext "subjectKeyIdentifier=hash" \
    -addext "authorityKeyIdentifier=keyid:always"
fi
chmod 0600 "${CA_DIR}/ca.key"
chmod 0644 "${CA_DIR}/ca.crt"

cat > "${OUTPUT}/openssl.cnf" <<EOF
[req]
prompt = no
distinguished_name = dn
req_extensions = req_ext
[dn]
CN = ${NAME}
[req_ext]
subjectAltName = @alt_names
basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature,keyEncipherment
extendedKeyUsage = serverAuth
[x509_ext]
subjectAltName = @alt_names
basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature,keyEncipherment
extendedKeyUsage = serverAuth
subjectKeyIdentifier = hash
authorityKeyIdentifier = keyid,issuer
[alt_names]
DNS.1 = ${NAME}
IP.1 = ${IP}
EOF

timeout 30 openssl req -new -newkey rsa:2048 -sha256 -nodes \
  -keyout "${OUTPUT}/server.key" -out "${OUTPUT}/server.csr" \
  -config "${OUTPUT}/openssl.cnf"
timeout 30 openssl x509 -req -sha256 -in "${OUTPUT}/server.csr" \
  -CA "${CA_DIR}/ca.crt" -CAkey "${CA_DIR}/ca.key" -CAcreateserial \
  -out "${OUTPUT}/server.crt" -days "${DAYS}" \
  -extensions x509_ext -extfile "${OUTPUT}/openssl.cnf"
chmod 0600 "${OUTPUT}/server.key"
chmod 0644 "${OUTPUT}/server.crt"
printf 'test certificate ready: %s\n' "${OUTPUT}"
