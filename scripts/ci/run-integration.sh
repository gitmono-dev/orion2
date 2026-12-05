#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "${ROOT}"

if [[ -z "${RUN_ID:-}" ]]; then
  echo "RUN_ID is required and must be exported first" >&2
  exit 1
fi

if ! command -v docker >/dev/null 2>&1; then
  echo "Docker is unavailable" >&2
  exit 1
fi
if ! docker info >/dev/null 2>&1; then
  echo "Docker is unavailable" >&2
  exit 1
fi

if [[ ! -f "${ROOT}/.env.test" ]]; then
  cp "${ROOT}/.env.test.example" "${ROOT}/.env.test"
fi

SCRIPTS="${ROOT}/scripts/test-infra"
ARTIFACT="${ROOT}/artifacts/pt01/${RUN_ID}"
mkdir -p "${ARTIFACT}"
ORIG=0
CLEAN=0
SESSION_TEST_LOG=""

run_step() {
  local name="$1"
  local rc=0
  shift
  if (( ORIG != 0 )); then
    return 0
  fi
  set +e
  "$@"
  rc=$?
  set -e
  if (( rc != 0 )); then
    ORIG="${rc}"
    echo "${name} failed with ${ORIG}" >&2
  fi
}

main_cleanup() {
  set +e
  "${SCRIPTS}/teardown.sh"
  local tear=$?
  "${SCRIPTS}/assert-cleaned.sh"
  local cleaned=$?
  if [[ -d "${ROOT}/.tmp/test-infra/${RUN_ID}/secrets" ]]; then
    rm -rf -- "${ROOT}/.tmp/test-infra/${RUN_ID}/secrets" || CLEAN=1
  fi
  if [[ -n "${SESSION_TEST_LOG}" ]]; then
    rm -f -- "${SESSION_TEST_LOG}" || CLEAN=1
  fi
  set -e
  if (( tear != 0 || cleaned != 0 )); then
    CLEAN=1
  fi
}

trap main_cleanup EXIT

run_orion_db_test() {
  local name="$1"
  local log="${ARTIFACT}/logs/${name}.txt"
  local rc=0
  if (( ORIG != 0 )); then
    return 0
  fi
  set +e
  set -o pipefail
  cargo test -p orion-db --test "${name}" -- --ignored --nocapture \
    2>&1 | tee "${log}"
  rc=${PIPESTATUS[0]}
  set +o pipefail
  set -e
  python3 "${ROOT}/scripts/ci/sanitize.py" --root "${ROOT}" "${log}"
  if (( rc != 0 )); then
    ORIG="${rc}"
    echo "orion-db ${name} failed with ${ORIG}" >&2
  fi
}

run_orion_logs_test() {
  local name="$1"
  local log="${ARTIFACT}/logs/${name}.txt"
  local rc=0
  if (( ORIG != 0 )); then
    return 0
  fi
  set +e
  set -o pipefail
  cargo test -p orion-logs --test "${name}" -- --ignored --nocapture \
    2>&1 | tee "${log}"
  rc=${PIPESTATUS[0]}
  set +o pipefail
  set -e
  python3 "${ROOT}/scripts/ci/sanitize.py" --root "${ROOT}" "${log}"
  if (( rc != 0 )); then
    ORIG="${rc}"
    echo "orion-logs ${name} failed with ${ORIG}" >&2
  fi
}

run_orion_server_test() {
  local name="$1"
  local log="${ARTIFACT}/logs/${name}.txt"
  local rc=0
  if (( ORIG != 0 )); then
    return 0
  fi
  set +e
  set -o pipefail
  cargo test -p orion-server --test "${name}" -- --ignored --nocapture \
    2>&1 | tee "${log}"
  rc=${PIPESTATUS[0]}
  set +o pipefail
  set -e
  python3 "${ROOT}/scripts/ci/sanitize.py" --root "${ROOT}" "${log}"
  if (( rc != 0 )); then
    ORIG="${rc}"
    echo "orion-server ${name} failed with ${ORIG}" >&2
  fi
}

run_session_capacity_test() {
  local rc=0
  if (( ORIG != 0 )); then
    return 0
  fi
  if ! SESSION_TEST_LOG="$(mktemp)"; then
    ORIG=1
    echo "session capacity test could not create its temporary output" >&2
    return 0
  fi
  if timeout --kill-after=5s 240s cargo test -p orion-server --lib -- \
    --ignored --exact ws::tests::prd56_pending_capacity_recovers_after_database_cleanup_failure \
    >"${SESSION_TEST_LOG}" 2>&1; then
    local summary
    if ! summary="$(python3 "${ROOT}/scripts/ci/parse_cargo_counts.py" --json "${SESSION_TEST_LOG}")"; then
      rc=1
    elif ! python3 -c 'import json,sys; c=json.load(sys.stdin); sys.exit(0 if c["status"] == "ok" and c["passed"] == 1 and c["failed"] == 0 and c["running_max"] == 1 else 1)' <<<"${summary}"; then
      rc=1
    fi
  else
    rc=$?
  fi
  if ! rm -f -- "${SESSION_TEST_LOG}"; then
    CLEAN=1
  else
    SESSION_TEST_LOG=""
  fi
  if (( rc != 0 )); then
    ORIG="${rc}"
    echo "session capacity regression failed with ${ORIG}" >&2
  else
    echo "session capacity regression passed: 1 test"
  fi
}

run_orion_support_test() {
  local name="$1"
  local log="${ARTIFACT}/logs/${name}.txt"
  local rc=0
  if (( ORIG != 0 )); then
    return 0
  fi
  set +e
  set -o pipefail
  cargo test -p orion-test-support --test "${name}" -- --ignored --nocapture \
    2>&1 | tee "${log}"
  rc=${PIPESTATUS[0]}
  set +o pipefail
  set -e
  python3 "${ROOT}/scripts/ci/sanitize.py" --root "${ROOT}" "${log}"
  if (( rc != 0 )); then
    ORIG="${rc}"
    echo "orion-test-support ${name} failed with ${ORIG}" >&2
  fi
}

run_orion_worker_test() {
  local name="$1"
  local log="${ARTIFACT}/logs/${name}.txt"
  local rc=0
  if (( ORIG != 0 )); then
    return 0
  fi
  set +e
  set -o pipefail
  cargo test -p orion-worker --test "${name}" -- --ignored --nocapture \
    2>&1 | tee "${log}"
  rc=${PIPESTATUS[0]}
  set +o pipefail
  set -e
  python3 "${ROOT}/scripts/ci/sanitize.py" --root "${ROOT}" "${log}"
  if (( rc != 0 )); then
    ORIG="${rc}"
    echo "orion-worker ${name} failed with ${ORIG}" >&2
  fi
}

run_step setup "${SCRIPTS}/setup.sh"
run_step ready "${SCRIPTS}/check-ready.sh"
run_step init "${SCRIPTS}/init-bucket.sh"
run_step empty "${SCRIPTS}/assert-empty-db.sh"
run_step roundtrip "${SCRIPTS}/object-roundtrip.sh"
run_step backup-source-identities "${SCRIPTS}/backup-identity-smoke.sh"
run_step pin-root-path-fixtures "${ROOT}/scripts/deploy/check-release-pins.sh" --pin-root-path-fixtures
run_step pin-root-checkout-fixtures "${ROOT}/scripts/deploy/check-release-pins.sh" --pin-root-checkout-fixtures
run_step pin-impersonation-fixtures "${ROOT}/scripts/deploy/check-release-pins.sh" --pin-impersonation-fixtures
run_step release-pin-rotation-fixtures "${ROOT}/scripts/deploy/rotate-release-pin.sh" --offline-fixtures
run_step release-command-contract "${ROOT}/scripts/deploy/check-release-pins.sh" --command-contract "${ROOT}/docs/plan/plan-20261030-production-rollout.md"
run_step image-record-fixtures python3 "${ROOT}/scripts/deploy/test-image-run-record.py"
run_step image-build-record-fixtures python3 "${ROOT}/scripts/deploy/test-local-image-build-record.py"
run_step local-build-bundle-fixtures python3 "${ROOT}/scripts/deploy/test-local-build-bundle.py"
run_step local-build-bundle-smoke-fixtures python3 "${ROOT}/scripts/deploy/test-local-build-bundle-smoke.py"
run_step local-core-manifest-fixtures python3 "${ROOT}/scripts/test-infra/test_local_core_manifests.py"
run_step local-monitoring-manifest-fixtures python3 "${ROOT}/scripts/test-infra/test_local_monitoring_manifests.py"
run_step local-control-manifest-fixtures python3 "${ROOT}/scripts/test-infra/test_local_control_manifests.py"
run_step local-backup-manifest-fixtures python3 "${ROOT}/scripts/test-infra/test_local_backup_manifests.py"
run_step local-backup-repository-fixtures python3 "${ROOT}/scripts/test-infra/test_local_backup_repository.py"
run_step local-backup-freeze-fixtures python3 "${ROOT}/scripts/test-infra/test_local_backup_freeze.py"
run_step local-backup-maintenance-fixtures python3 "${ROOT}/scripts/test-infra/test_local_backup_maintenance.py"
run_step local-backup-schedule-fixtures python3 "${ROOT}/scripts/test-infra/test_local_backup_schedule.py"
run_step local-operations-fixtures python3 "${ROOT}/scripts/test-infra/local_operations_aggregate.py"
run_step local-operations-manifest-fixtures python3 "${ROOT}/scripts/test-infra/test_local_operations_manifests.py"
run_step local-operations-installation-fixtures python3 "${ROOT}/scripts/test-infra/test_local_operations_installation.py"
run_step local-operations-install-tool-gate-fixtures python3 "${ROOT}/scripts/test-infra/test_local_operations_install_tool_gate.py"
run_step local-operations-install-prewrite-fixtures python3 "${ROOT}/scripts/test-infra/test_local_operations_install_prewrite.py"
run_step local-install-fault-guard-fixtures python3 "${ROOT}/scripts/test-infra/test_local_install_fault_guard.py"
run_step local-install-fault-guard-rejection-fixtures python3 "${ROOT}/scripts/test-infra/test_local_install_fault_guard_rejections.py"
run_step local-operations-install-record-failure-fixtures python3 "${ROOT}/scripts/test-infra/test_local_operations_install_record_failure.py"
run_step local-operations-target-parity-fixtures python3 "${ROOT}/scripts/test-infra/test_local_operations_target_parity.py"
run_step local-installed-backup-fixtures python3 "${ROOT}/scripts/test-infra/test_local_installed_backup.py"
run_step local-installed-ops-smoke env ORION_LOCAL_TEST_ONLY=1 ORION_EXPECTED_STAGING_TOOL_SHA="$(libra rev-parse HEAD)" "${ROOT}/scripts/deploy/staging-smoke.sh" installed-ops
run_step local-cutover-contract-fixtures python3 "${ROOT}/scripts/deploy/test-local-cutover-contract.py"
run_step local-cutover-runtime-fixtures python3 "${ROOT}/scripts/deploy/test-local-cutover-runtime.py"
run_step local-cutover-isolation "${ROOT}/scripts/deploy/check-cutover.sh" isolation --offline
run_step local-operator-provenance-fixtures "${ROOT}/scripts/deploy/check-operator-provenance.sh" --offline-fixtures
run_step local-staging-tool-provenance-fixtures python3 "${ROOT}/scripts/test-infra/test_local_staging_tool_provenance.py"
run_step local-staging-core-fixtures python3 "${ROOT}/scripts/deploy/test-local-staging-core.py"
run_step local-staging-retry-fixtures python3 "${ROOT}/scripts/deploy/test-local-staging-retry.py"
run_step local-staging-sse-fixtures python3 "${ROOT}/scripts/deploy/test-local-staging-sse.py"
run_step local-staging-recovery-fixtures python3 "${ROOT}/scripts/deploy/test-local-staging-recovery.py"
run_step local-staging-lease-fixtures python3 "${ROOT}/scripts/deploy/test-local-staging-lease.py"
run_step local-encrypted-backup-fixtures python3 "${ROOT}/scripts/test-infra/test_local_encrypted_backup.py"
run_step legacy-rotation-fixtures "${ROOT}/scripts/deploy/check-release-pins.sh" --legacy-rotation-fixtures "${ROOT}/docs/plan/plan-20261030-production-rollout.md"
run_step generic-root-fixtures "${ROOT}/scripts/deploy/check-release-pins.sh" --generic-root-fixtures

INFRA_LOG="${ARTIFACT}/infra_harness.log"
if (( ORIG == 0 )); then
  set +e
  set -o pipefail
  cargo test -p orion-test-support --test infra_harness -- --ignored --nocapture \
    2>&1 | tee "${INFRA_LOG}"
  ORIG=${PIPESTATUS[0]}
  set +o pipefail
  set -e
  if (( ORIG == 0 )); then
    if ! python3 "${ROOT}/scripts/ci/parse_cargo_counts.py" "${INFRA_LOG}" >/dev/null; then
      ORIG=1
    fi
  fi
fi

run_step empty2 "${SCRIPTS}/assert-empty-db.sh"
if (( ORIG == 0 )); then
  mkdir -p "${ARTIFACT}/logs"
fi
run_orion_db_test migrate
run_orion_db_test tasks
run_orion_db_test leases
run_orion_db_test target_status
run_orion_db_test images
run_orion_db_test log_cursor
run_orion_db_test crash_windows
run_orion_db_test forward_upgrade
run_orion_db_test source_binding
run_orion_db_test cancel_and_lock_order
run_orion_db_test cl_ci_outbox
run_orion_db_test log_lease
run_orion_logs_test append
run_orion_logs_test hub
run_orion_logs_test resume
run_orion_logs_test rustfs
if "${ROOT}/scripts/ci/gcs-target-enabled.sh"; then
  run_orion_logs_test gcs_contract
fi
run_orion_server_test http
run_orion_server_test task_list
run_orion_server_test workers_status
run_orion_server_test task_source_binding
run_orion_server_test task_retry
run_orion_server_test task_cancel
run_orion_server_test mega2_webhook
run_orion_server_test ci_callback
run_orion_server_test outbox_redrive
run_orion_server_test ws
run_orion_server_test ws_ack
run_orion_server_test ws_output
run_orion_server_test sse
run_orion_server_test targets
run_orion_server_test janitor
run_orion_server_test app_state
run_orion_server_test production_bootstrap
run_session_capacity_test
run_orion_server_test production_healthcheck
run_step staging-server-build cargo build -p orion-server --bin orion-server
export ORION_SERVER_BIN="${ROOT}/target/debug/orion-server"
run_orion_support_test staging_worker
run_orion_worker_test coordinator_lifecycle
run_orion_worker_test fake_buck2_flow
run_orion_worker_test libra_to_buck2
run_step local-restore-db-lifecycle "${SCRIPTS}/restore-db-lifecycle-smoke.sh"
run_step local-restore-rto "${SCRIPTS}/restore-rto-smoke.py"

trap - EXIT
main_cleanup

if [[ -f "${INFRA_LOG}" ]]; then
  python3 "${ROOT}/scripts/ci/sanitize.py" --root "${ROOT}" "${INFRA_LOG}"
fi

WRAPPER_LOG="${ARTIFACT}/logs/with_run_lifecycle.log"
if (( ORIG == 0 )); then
  set +e
  set -o pipefail
  {
    for ordinal in 1 2; do
      RUN_ID="${RUN_ID}-success-${ordinal}" "${SCRIPTS}/with-run.sh" \
        cargo test -p orion-server --test production_bootstrap -- \
        --ignored --test-threads=1 prd01_ || exit
    done
    failure_run_id="${RUN_ID}-failure"
    set +e
    RUN_ID="${failure_run_id}" "${SCRIPTS}/with-run.sh" bash -c 'exit 23'
    expected_rc=$?
    set -e
    if (( expected_rc != 23 )); then
      echo "with-run.sh did not preserve the command failure" >&2
      exit 1
    fi
    RUN_ID="${failure_run_id}" "${SCRIPTS}/assert-cleaned.sh"
    test ! -e "${ROOT}/.tmp/test-infra/${failure_run_id}"
    echo "with-run lifecycle passed: success=2 failure=1 cleanup=3"
  } 2>&1 | tee "${WRAPPER_LOG}"
  ORIG=${PIPESTATUS[0]}
  set +o pipefail
  set -e
fi
if [[ -f "${WRAPPER_LOG}" ]]; then
  python3 "${ROOT}/scripts/ci/sanitize.py" --root "${ROOT}" "${WRAPPER_LOG}"
elif (( ORIG == 0 )); then
  echo "missing with-run lifecycle log" >&2
  ORIG=1
fi

set +e
"${SCRIPTS}/isolation-test.sh"
ISO=$?
set -e
if (( ORIG == 0 )); then
  ORIG="${ISO}"
fi

if (( ORIG != 0 )); then
  exit "${ORIG}"
fi
if (( CLEAN != 0 )); then
  echo "cleanup failure" >&2
  exit 1
fi
exit 0
