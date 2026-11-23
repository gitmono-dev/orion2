#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "${ROOT}"

DIR="${1:-}"
if [[ -z "${DIR}" ]]; then
  echo "usage: scripts/ci/collect-evidence.sh artifacts/pt01/<RUN_ID>" >&2
  exit 1
fi
if [[ -z "${RUN_ID:-}" ]]; then
  echo "RUN_ID is required and must be exported first" >&2
  exit 1
fi

mkdir -p "${DIR}/logs" "${DIR}/counts"
source_sha() {
  if command -v libra >/dev/null 2>&1 && [[ -d "${ROOT}/.libra" ]]; then
    libra log -n 1 --format='%H'
    return 0
  fi
  if command -v git >/dev/null 2>&1 && git -C "${ROOT}" rev-parse HEAD >/dev/null 2>&1; then
    git -C "${ROOT}" rev-parse HEAD
    return 0
  fi
  echo "unable to determine source SHA" >&2
  return 1
}

source_sha > "${DIR}/source_sha.txt"
rustc --version --verbose > "${DIR}/rustc.txt"
python3 - "${ROOT}/rust-toolchain.toml" "${DIR}/toolchain.txt" <<'PY'
from pathlib import Path
import sys
src, dest = Path(sys.argv[1]), Path(sys.argv[2])
channel = "unknown"
for line in src.read_text(encoding="utf-8").splitlines():
    if line.startswith("channel"):
        channel = line.split("=", 1)[1].strip().strip('"')
        break
dest.write_text(f"channel={channel}\n", encoding="utf-8")
PY

if [[ -n "${GITHUB_SERVER_URL:-}" && -n "${GITHUB_REPOSITORY:-}" && -n "${GITHUB_RUN_ID:-}" ]]; then
  printf '%s/%s/actions/runs/%s\n' "${GITHUB_SERVER_URL}" "${GITHUB_REPOSITORY}" "${GITHUB_RUN_ID}" \
    > "${DIR}/workflow_url.txt"
else
  printf 'local (GitHub Actions URL not applicable; RUN_ID=%s)\n' "${RUN_ID}" \
    > "${DIR}/workflow_url.txt"
fi

record_test() {
  local name="$1"
  shift
  local log="${DIR}/logs/${name}.txt"
  set +e
  "$@" >"${log}" 2>&1
  local rc=$?
  set -e
  python3 "${ROOT}/scripts/ci/sanitize.py" --root "${ROOT}" "${log}"
  python3 "${ROOT}/scripts/ci/parse_cargo_counts.py" --json --name "${name}" "${log}" \
    > "${DIR}/counts/${name}.json"
  return "${rc}"
}

STATUS=0
record_test bootstrap cargo test -p orion-contracts --test bootstrap || STATUS=$?
record_test wire_fixtures cargo test -p orion-contracts --test wire_fixtures || STATUS=$?
record_test schema_snapshot cargo test -p orion-contracts --test schema_snapshot || STATUS=$?
record_test rejection_cases cargo test -p orion-contracts --test rejection_cases || STATUS=$?
record_test contract_harness cargo test -p orion-test-support --test contract_harness || STATUS=$?
record_test fake_worker cargo test -p orion-test-support --test fake_worker || STATUS=$?
record_test fake_vm cargo test -p orion-test-support --test fake_vm || STATUS=$?
record_test blackbox cargo test -p orion-test-support --test blackbox -- --nocapture || STATUS=$?

if [[ -f "${DIR}/infra_harness.log" ]]; then
  python3 "${ROOT}/scripts/ci/parse_cargo_counts.py" --json --name infra_harness \
    "${DIR}/infra_harness.log" > "${DIR}/counts/infra_harness.json" || STATUS=$?
else
  echo "missing infra_harness.log; run scripts/ci/run-integration.sh first" >&2
  STATUS=1
fi

parse_existing_orion_db_log() {
  local name="$1"
  local log="${DIR}/logs/${name}.txt"
  if [[ ! -f "${log}" ]]; then
    echo "missing ${log}; run scripts/ci/run-integration.sh first" >&2
    STATUS=1
    return 0
  fi
  python3 "${ROOT}/scripts/ci/sanitize.py" --root "${ROOT}" "${log}" || STATUS=$?
  python3 "${ROOT}/scripts/ci/parse_cargo_counts.py" --json --name "${name}" "${log}" \
    > "${DIR}/counts/${name}.json" || STATUS=$?
}

parse_existing_orion_db_log migrate
parse_existing_orion_db_log tasks
parse_existing_orion_db_log leases
parse_existing_orion_db_log target_status
parse_existing_orion_db_log images
parse_existing_orion_db_log log_cursor
parse_existing_orion_db_log crash_windows
parse_existing_orion_db_log forward_upgrade
parse_existing_orion_db_log source_binding
parse_existing_orion_db_log cancel_and_lock_order
parse_existing_orion_db_log log_lease
parse_existing_orion_db_log append
parse_existing_orion_db_log hub
parse_existing_orion_db_log resume
parse_existing_orion_db_log rustfs
parse_existing_orion_db_log http
parse_existing_orion_db_log task_source_binding
parse_existing_orion_db_log task_cancel
parse_existing_orion_db_log ws
parse_existing_orion_db_log ws_ack
parse_existing_orion_db_log ws_output
parse_existing_orion_db_log sse
parse_existing_orion_db_log targets
parse_existing_orion_db_log janitor
parse_existing_orion_db_log app_state
parse_existing_orion_db_log production_bootstrap
parse_existing_orion_db_log production_healthcheck
parse_existing_orion_db_log staging_worker
parse_existing_orion_db_log coordinator_lifecycle
parse_existing_orion_db_log fake_buck2_flow

python3 - "${DIR}/counts" "${DIR}/case_counts.json" <<'PY'
import json, sys
from pathlib import Path
src, dest = Path(sys.argv[1]), Path(sys.argv[2])
out = {}
for path in sorted(src.glob("*.json")):
    out[path.stem] = json.loads(path.read_text(encoding="utf-8"))
dest.write_text(json.dumps(out, indent=2) + "\n", encoding="utf-8")
PY

python3 "${ROOT}/scripts/ci/sanitize.py" --root "${ROOT}" "${DIR}/case_counts.json" \
  "${DIR}/workflow_url.txt" "${DIR}/source_sha.txt" "${DIR}/rustc.txt" "${DIR}/toolchain.txt"

exit "${STATUS}"
