#!/usr/bin/env bash
set -euo pipefail
umask 077

# The expected record is prepared independently of the tool being invoked.
if [[ "${1:-}" != "--root" || "${3:-}" != "--expected-record" || "${5:-}" != "--" || "$#" -lt 5 ]]; then
  printf 'usage: with-staging-tool.sh --root ROOT --expected-record RECORD -- [staging-worker-smoke arguments]\n' >&2
  exit 2
fi
TOOL_ROOT="$2"
EXPECTED_RECORD="$4"
shift 5
[[ "${RUN_ID:-}" =~ ^[a-z0-9][a-z0-9-]{0,47}$ ]] || { printf 'RUN_ID is required and must be valid\n' >&2; exit 2; }
[[ "$#" -eq 1 && ( "$1" == secure || "$1" == protocol || "$1" == retry-targets || "$1" == sse || "$1" == dependency-failure || "$1" == lease-recovery || "$1" == installed-ops || "$1" == reconnect || "$1" == recovery ) ]] || {
  printf 'a single staging-worker smoke mode is required\n' >&2
  exit 2
}
PYTHONPATH="${TOOL_ROOT}/scripts/test-infra" python3 - "${TOOL_ROOT}" "${EXPECTED_RECORD}" <<'PY'
import os
import sys
from pathlib import Path

from local_staging_tool_provenance import verify_expected_record

verify_expected_record(Path(sys.argv[1]), os.environ["RUN_ID"], Path(sys.argv[2]))
PY
export ORION_STAGING_EXPECTED_RECORD="${EXPECTED_RECORD}"
if [[ "$1" == installed-ops ]]; then
  ORION_LOCAL_TEST_ONLY=1 ORION_EXPECTED_STAGING_TOOL_SHA="$(cd "${TOOL_ROOT}" && libra rev-parse HEAD)" \
    "${TOOL_ROOT}/scripts/deploy/staging-smoke.sh" "$@"
else
  "${TOOL_ROOT}/scripts/deploy/staging-worker-smoke.sh" "$@"
fi
PYTHONPATH="${TOOL_ROOT}/scripts/test-infra" python3 - "${TOOL_ROOT}" "${EXPECTED_RECORD}" "${ORION_STAGING_RECORD_ROOT:?ORION_STAGING_RECORD_ROOT is required}" "$@" <<'PY'
import os
import sys
from pathlib import Path

from local_staging_tool_provenance import write_actual_record

path = write_actual_record(
    Path(sys.argv[1]),
    os.environ["RUN_ID"],
    Path(sys.argv[3]),
    Path(sys.argv[2]),
    sys.argv[4:],
)
print(f"local staging tool provenance ok: {path}")
PY
