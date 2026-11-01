#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
MODE="${1:-}"
if [[ "${MODE}" != "history" && "${MODE}" != "sse" && "${MODE}" != "failure" && "${MODE}" != "saturation" ]]; then
  echo "usage: scripts/deploy/check-streaming.sh history|sse|failure|saturation" >&2
  exit 2
fi

python3 - "${ROOT}" "${MODE}" <<'PY'
from pathlib import Path
import sys

root, mode = Path(sys.argv[1]), sys.argv[2]
if mode == "saturation":
    source = (root / "crates/orion-server/src/ws.rs").read_text(encoding="utf-8")
    for forbidden in ("UnboundedSender", "UnboundedReceiver", "unbounded_channel"):
        if forbidden in source:
            raise SystemExit(f"unbounded worker channel remains: {forbidden}")
    required = (
        "const WORKER_OUTBOUND_CAPACITY: usize = 256;",
        "tokio::sync::mpsc::channel(WORKER_OUTBOUND_CAPACITY)",
        "connection.try_reserve()?",
        "permit.send(message)",
        "tasks.closed.changed()",
    )
else:
    source = (root / "crates/orion-server/src/sse.rs").read_text(encoding="utf-8")
    for forbidden in ("let mut frames", "HashSet", "seen.insert"):
        if forbidden in source:
            raise SystemExit(f"unbounded history state remains: {forbidden}")
    if mode == "history":
        required = (
            "LOG_READ_LIMIT_MAX",
            "chunk_high_watermark",
            "complete_watermark",
            "page.pop_front()",
            "(state.read_page)(cursor).await",
        )
    elif mode == "sse":
        required = (
            "orion_logs::HUB_CAPACITY",
            "tokio::sync::mpsc::channel(orion_logs::HUB_CAPACITY)",
            "state.buffered.len() >= orion_logs::HUB_CAPACITY",
            "SSE_GAP_TIMEOUT",
            "SSE_KEEPALIVE_INTERVAL",
            "gap_expired",
            ": keepalive\\n\\n",
        )
    else:
        required = (
            "sender.closed()",
            "gap_expired",
            "state.buffered.len() >= orion_logs::HUB_CAPACITY",
            "data: {\\\"code\\\":\\\"unavailable\\\"}\\n\\n",
        )
for required_item in required:
    if required_item not in source:
        raise SystemExit(f"missing bounded streaming mechanism: {required_item}")
if mode == "sse":
    nginx = (root / "deploy" / "nginx.conf").read_text(encoding="utf-8")
    for required_item in ("proxy_buffering off;", "proxy_read_timeout 60s;"):
        if nginx.count(required_item) != 1:
            raise SystemExit(f"missing or duplicated SSE proxy directive: {required_item}")
print(f"streaming {mode} structure ok")
PY

cd "${ROOT}"
case "${MODE}" in
  history)
    cargo test -p orion-server --lib prd25_
    ;;
  sse)
    cargo test -p orion-server --lib prd08_
    ;;
  failure)
    cargo test -p orion-server --lib prd55_
    ;;
  saturation)
    cargo test -p orion-server --lib prd22_
    ;;
esac
printf 'streaming %s ok\n' "${MODE}"
