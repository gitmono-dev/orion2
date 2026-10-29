#!/usr/bin/env bash
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/common.sh"

load_env_test
load_manifest
verify_ownership

object="${ORION_TEST_S3_PREFIX}/probe.txt"
compose exec -T rustfs-init /bin/sh -c "
set -eu
printf 'signed-ok\n' | /usr/bin/rc pipe rustfs/${ORION_TEST_S3_BUCKET}/${object} >/dev/null
got=\$(/usr/bin/rc cat rustfs/${ORION_TEST_S3_BUCKET}/${object})
[ \"\$got\" = \"signed-ok\" ]
"

code="$(curl -sS -o /tmp/orion-unauth-get.out -w '%{http_code}' "${RUSTFS_ENDPOINT}/${ORION_TEST_S3_BUCKET}/${object}" || true)"
if [[ "${code}" == "200" ]]; then
  echo "unauthenticated GET must be denied after signed PUT, got HTTP ${code}" >&2
  exit 1
fi
code="$(curl -sS -o /tmp/orion-unauth-put.out -w '%{http_code}' -X PUT --data-binary 'denied' "${RUSTFS_ENDPOINT}/${ORION_TEST_S3_BUCKET}/${ORION_TEST_S3_PREFIX}/denied.txt" || true)"
if [[ "${code}" == "200" || "${code}" == "201" ]]; then
  echo "unauthenticated PUT must be denied, got HTTP ${code}" >&2
  exit 1
fi

compose exec -T rustfs-init /bin/sh -c "
set -eu
/usr/bin/rc rm rustfs/${ORION_TEST_S3_BUCKET}/${object} >/dev/null
"
echo "signed object roundtrip ok"
