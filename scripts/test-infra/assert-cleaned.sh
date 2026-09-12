#!/usr/bin/env bash
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/common.sh"

derived_names
leftover="$(namespace_lines)"
if [[ -n "${leftover}" ]]; then
  echo "owned or compose-project resources remain for RUN_ID=${RUN_ID}" >&2
  printf '%s\n' "${leftover}" >&2
  exit 1
fi
assert_prefix_absent
if [[ -f "${MANIFEST_FILE}" ]]; then
  echo "manifest still present: ${MANIFEST_FILE}" >&2
  exit 1
fi
echo "cleaned: ${RUN_ID}"
