#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "${ROOT}"
CASE_SECS="${ORION_BLACKBOX_CASE_SECS:-30}"
OVERALL_SECS="${ORION_BLACKBOX_OVERALL_SECS:-300}"
export ORION_BLACKBOX_CASE_SECS="${CASE_SECS}"
timeout --preserve-status --signal=TERM --kill-after=5 "${OVERALL_SECS}" \
  cargo test -p orion-test-support --test blackbox -- --nocapture --test-threads=1
