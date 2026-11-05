#!/usr/bin/env bash
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/common.sh"

load_env_test
load_manifest
verify_ownership
begin_deadline
wait_for_service_healthy rustfs-init
compose exec -T rustfs-init /bin/sh -c "/usr/bin/rc anonymous set private rustfs/${ORION_TEST_S3_BUCKET} && /usr/bin/rc ls rustfs/${ORION_TEST_S3_BUCKET} >/dev/null"
echo "bucket ready: ${ORION_TEST_S3_BUCKET}"
