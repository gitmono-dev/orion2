#!/usr/bin/env bash
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/common.sh"

load_env_test
derived_names
verify_ownership
compose down --volumes >/dev/null
rm -f "${MANIFEST_FILE}" || true
echo "teardown complete: ${COMPOSE_PROJECT}"
