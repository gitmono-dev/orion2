#!/bin/sh
set -eu

endpoint="http://rustfs:9000"
mc alias set rustfs "${endpoint}" "${ORION_TEST_S3_ACCESS_KEY_ID}" "${ORION_TEST_S3_SECRET_ACCESS_KEY}"
i=0
while [ "${i}" -lt 60 ]; do
  if mc mb -p "rustfs/${ORION_TEST_S3_BUCKET}"; then
    break
  fi
  i=$((i + 1))
  sleep 1
done
mc anonymous set none "rustfs/${ORION_TEST_S3_BUCKET}"
touch /tmp/orion-rustfs-init-ready
while true; do
  mc ls "rustfs/${ORION_TEST_S3_BUCKET}" >/dev/null
  sleep 5
done
