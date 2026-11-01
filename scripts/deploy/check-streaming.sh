#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
if [[ "$#" -ne 1 || "$1" != "history" ]]; then
  echo "usage: scripts/deploy/check-streaming.sh history" >&2
  exit 2
fi

python3 - "${ROOT}" <<'PY'
from pathlib import Path
import sys

source = (Path(sys.argv[1]) / "crates/orion-server/src/sse.rs").read_text(encoding="utf-8")
for forbidden in ("let mut frames", "HashSet", "seen.insert"):
    if forbidden in source:
        raise SystemExit(f"unbounded history state remains: {forbidden}")
for required in (
    "LOG_READ_LIMIT_MAX",
    "chunk_high_watermark",
    "complete_watermark",
    "page.pop_front()",
    "(state.read_page)(cursor).await",
):
    if required not in source:
        raise SystemExit(f"missing bounded history mechanism: {required}")
print("streaming history structure ok")
PY

cd "${ROOT}"
cargo test -p orion-server --lib prd25_
printf 'streaming history ok\n'
