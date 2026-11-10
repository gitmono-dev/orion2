#!/usr/bin/env bash
set -euo pipefail
umask 077

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
export PYTHONDONTWRITEBYTECODE=1
bash -n "${ROOT}/scripts/deploy/check-cutover.sh"
python3 "${ROOT}/scripts/deploy/test-local-cutover-contract.py"
python3 "${ROOT}/scripts/deploy/test-local-cutover-runtime.py"
for mode in rehearse cutover observe; do
  RUN_ID="deployment-contract-${mode}" "${ROOT}/scripts/deploy/check-cutover.sh" "${mode}" --offline
done
RUN_ID="deployment-contract-isolation" "${ROOT}/scripts/deploy/check-cutover.sh" isolation --offline
"${ROOT}/scripts/deploy/check-operator-provenance.sh" --offline-fixtures
printf 'local deployment artifacts ok\n'
