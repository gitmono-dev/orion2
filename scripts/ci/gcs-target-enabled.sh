#!/usr/bin/env bash
set -euo pipefail

bucket="${ORION_TEST_GCS_BUCKET:-}"
if [[ -n "${bucket//[[:space:]]/}" ]]; then
  exit 0
fi
exit 1
