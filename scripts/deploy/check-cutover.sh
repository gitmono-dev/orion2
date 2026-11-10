#!/usr/bin/env bash
set -euo pipefail
umask 077

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
[[ "${1:-}" =~ ^(rehearse|cutover|observe|isolation)$ && "${2:-}" == "--offline" ]] || {
  printf 'usage: check-cutover.sh rehearse|cutover|observe|isolation --offline [--fixture-root ROOT]\n' >&2
  exit 2
}
MODE="$1"
shift 2
FIXTURE_ROOT=""
if [[ "$#" -eq 2 && "$1" == "--fixture-root" ]]; then
  FIXTURE_ROOT="$2"
elif [[ "$#" -ne 0 ]]; then
  printf 'a single --fixture-root ROOT is allowed\n' >&2
  exit 2
fi
export RUN_ID="${RUN_ID:-cutover-contract}"
export PYTHONDONTWRITEBYTECODE=1
PYTHONPATH="${ROOT}/scripts/deploy" python3 - "${MODE}" "${FIXTURE_ROOT}" <<'PY'
import os
from pathlib import Path
import sys
from local_cutover_contract import offline_check
from local_cutover_runtime import isolation

root = Path(sys.argv[2]).absolute() if sys.argv[2] else None
if root is not None:
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
if sys.argv[1] == "isolation":
    isolation(os.environ["RUN_ID"], root)
    raise SystemExit(0)
offline_check(sys.argv[1], os.environ["RUN_ID"], root)
PY
