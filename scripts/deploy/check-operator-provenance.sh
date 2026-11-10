#!/usr/bin/env bash
set -euo pipefail
umask 077

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
export PYTHONDONTWRITEBYTECODE=1

if [[ "${1:-}" == "--offline-fixtures" && "$#" -eq 1 ]]; then
  python3 "${ROOT}/scripts/deploy/test-local-operator-provenance.py"
  exit
fi

[[ "${1:-}" == "--operator-root" && "$#" -eq 2 ]] || {
  printf 'usage: check-operator-provenance.sh --operator-root ROOT | --offline-fixtures\n' >&2
  exit 2
}
PYTHONPATH="${ROOT}/scripts/deploy" python3 - "$2" <<'PY'
from pathlib import Path
import sys
from local_operator_provenance import verify_operator

print(verify_operator(Path(sys.argv[1])))
PY
