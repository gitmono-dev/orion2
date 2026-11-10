#!/usr/bin/env bash
set -euo pipefail
umask 077

# A staging card supplies one new executable member to the verified tool set.
case "${4:-}" in
  scripts/deploy/local-staging-retry.py|scripts/deploy/local-staging-sse.py|scripts/deploy/local-staging-recovery.py|scripts/deploy/local-staging-lease.py|scripts/deploy/staging-smoke.sh) valid_member=1 ;;
  *) valid_member=0 ;;
esac
if [[ "$#" -ne 4 || "${1:-}" != "--root" || "${3:-}" != "--member" || "${valid_member}" != "1" ]]; then
  printf 'usage: with-local-staging-source.sh --root ROOT --member scripts/deploy/local-staging-{retry,sse,recovery,lease}.py or scripts/deploy/staging-smoke.sh\n' >&2
  exit 2
fi
ROOT="$2"
export ORION_STAGING_SOURCE_ROOT="${ROOT}"
export ORION_STAGING_SOURCE_MEMBER="$4"
export RUN_ID
python3 - <<'PY'
import hashlib
import json
import os
from pathlib import Path
import sys

sys.path.insert(0, str(Path(os.environ["ORION_STAGING_SOURCE_ROOT"]) / "scripts/test-infra"))
from local_staging_tool_provenance import _canonical_directory, _read_source

root = Path(os.environ["ORION_STAGING_SOURCE_ROOT"])
member = os.environ["ORION_STAGING_SOURCE_MEMBER"]
expected_record = os.environ.get("ORION_STAGING_EXPECTED_RECORD")
if expected_record:
    record_root = Path(expected_record).parent
else:
    record_root = Path(os.environ["ORION_STAGING_RECORD_ROOT"]) / os.environ["RUN_ID"]
    record_root.mkdir(mode=0o700, exist_ok=True)
record_root = _canonical_directory(record_root, "invalid-staging-record-root")
components = {
    "scripts/deploy/local-staging-retry.py": (
        "staging-retry-source", "orion2.local-staging-retry-source.v1", "retry-source-provenance.json",
    ),
    "scripts/deploy/local-staging-sse.py": (
        "staging-sse-source", "orion2.local-staging-sse-source.v1", "sse-source-provenance.json",
    ),
    "scripts/deploy/local-staging-recovery.py": (
        "staging-recovery-source", "orion2.local-staging-recovery-source.v1", "recovery-source-provenance.json",
    ),
    "scripts/deploy/local-staging-lease.py": (
        "staging-lease-source", "orion2.local-staging-lease-source.v1", "lease-source-provenance.json",
    ),
    "scripts/deploy/staging-smoke.sh": (
        "staging-installed-ops-source", "orion2.local-staging-installed-ops-source.v1", "installed-ops-source-provenance.json",
    ),
}
component, schema, filename = components[member]
expected = record_root / filename
source = _read_source(
    _canonical_directory(root, "invalid-staging-tool-root"), member,
    staging_retry_source=True,
)
if not source["executable"]:
    raise SystemExit(f"{component} is not executable")
body = {
    "component": component,
    "run_id": os.environ["RUN_ID"],
    "schema": schema,
    "source": source,
}
envelope = {
    "provenance": body,
    "provenance_sha256": hashlib.sha256(
        (json.dumps(body, sort_keys=True, separators=(",", ":")) + "\n").encode()
    ).hexdigest(),
}
content = (json.dumps(envelope, sort_keys=True, separators=(",", ":")) + "\n").encode()
descriptor = os.open(
    expected,
    os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC | os.O_NOFOLLOW,
    0o600,
)
with os.fdopen(descriptor, "wb") as destination:
    destination.write(content)
    destination.flush()
    os.fsync(destination.fileno())
if expected.read_bytes() != content:
    raise SystemExit(f"{component} readback failed")
print(f"{component}: sha256 verified and read back")
PY
