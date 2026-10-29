#!/bin/sh
set -eu

endpoint="http://rustfs:9000"
/usr/bin/rc alias set rustfs "${endpoint}" "${ORION_TEST_S3_ACCESS_KEY_ID}" "${ORION_TEST_S3_SECRET_ACCESS_KEY}"
i=0
while [ "${i}" -lt 60 ]; do
  if /usr/bin/rc mb --ignore-existing "rustfs/${ORION_TEST_S3_BUCKET}"; then
    break
  fi
  i=$((i + 1))
  sleep 1
done
/usr/bin/rc anonymous set private "rustfs/${ORION_TEST_S3_BUCKET}"
touch /tmp/orion-rustfs-init-ready
while true; do
  /usr/bin/rc ls "rustfs/${ORION_TEST_S3_BUCKET}" >/dev/null
  sleep 5
done
