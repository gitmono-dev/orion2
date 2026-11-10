#!/usr/bin/env bash
set -euo pipefail
umask 077

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
[[ "${1:-}" == "installed-ops" && "$#" -eq 1 ]] || { printf 'usage: staging-smoke.sh installed-ops\n' >&2; exit 2; }
[[ "${RUN_ID:-}" =~ ^[a-z0-9][a-z0-9-]{0,47}$ ]] || { printf 'RUN_ID is required\n' >&2; exit 2; }
[[ "${ORION_LOCAL_TEST_ONLY:-}" == "1" ]] || { printf 'installed-ops requires an explicit local test scope\n' >&2; exit 2; }
STAGING_TOOL_SHA="$(libra rev-parse HEAD)"
[[ "${STAGING_TOOL_SHA:-}" == "${ORION_EXPECTED_STAGING_TOOL_SHA:?expected local staging tool SHA is required}" ]] || { printf 'staging tool HEAD mismatch\n' >&2; exit 1; }

WORK="$(mktemp -d "${TMPDIR:-/tmp}/orion2-${RUN_ID}-installed.XXXXXX")"
SOURCE_RECORD=""
cleanup() {
  local result=$?
  trap - EXIT
  python3 - "${WORK}" "${SOURCE_RECORD}" "${ORION_STAGING_EXPECTED_RECORD:-}" <<'PY'
from pathlib import Path
import os
import shutil
import stat
import sys

root = Path(sys.argv[1])
source_record = Path(sys.argv[2]) if sys.argv[2] else None
wrapped = bool(sys.argv[3])
if source_record is not None and not wrapped:
    source_record.unlink(missing_ok=True)
    source_record.parent.rmdir()
if root.is_dir() and root.name.startswith("orion2-") and "-installed." in root.name:
    for current, directories, files in os.walk(root, topdown=False, followlinks=False):
        current_path = Path(current)
        for name in files:
            path = current_path / name
            if not path.is_symlink():
                path.chmod(0o600)
        for name in directories:
            path = current_path / name
            if not path.is_symlink():
                path.chmod(0o700)
        current_path.chmod(0o700)
    shutil.rmtree(root)
PY
  exit "${result}"
}
trap cleanup EXIT

mkdir -p "${WORK}/source" "${WORK}/manifests" "${WORK}/installations"
chmod 0700 "${WORK}" "${WORK}/source" "${WORK}/manifests" "${WORK}/installations"
python3 - "${WORK}/source/database.dump" "${WORK}/source/objects.index" <<'PY'
from pathlib import Path
import sys

Path(sys.argv[1]).write_bytes(bytes(range(256)) * 32)
Path(sys.argv[2]).write_bytes(bytes(reversed(range(256))) * 16)
PY

export PYTHONPATH="${ROOT}/scripts/test-infra"
MANIFEST="$(python3 - "${ROOT}" "${RUN_ID}" "${WORK}/manifests" <<'PY'
from pathlib import Path
import sys
from local_operations_manifests import create_operations_manifest
print(create_operations_manifest(Path(sys.argv[1]), sys.argv[2], Path(sys.argv[3])))
PY
)"
TOOL_SHA256="$(sha256sum "${ROOT}/scripts/test-infra/local_operations_installation.py" | cut -d\  -f1)"
INSTALL="$(python3 - "${ROOT}" "${MANIFEST}" "${RUN_ID}" "${WORK}/installations" "${TOOL_SHA256}" <<'PY'
from pathlib import Path
import sys
from local_operations_installation import install_operations_fixture
print(install_operations_fixture(Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3], Path(sys.argv[4]), expected_tool_sha256=sys.argv[5]).path)
PY
)"
HELPER="${INSTALL}/scripts/test-infra/local_installed_backup.py"
UNIT="${WORK}/orion2-installed-backup.service"
cat > "${UNIT}" <<EOF
[Unit]
Description=Orion2 local installed backup fixture
[Service]
Type=oneshot
WorkingDirectory=${WORK}
ExecStart=$(command -v python3) ${HELPER} backup --work ${WORK} --run-id ${RUN_ID} --backup-id timer-001
EOF
cat > "${WORK}/orion2-installed-backup.timer" <<'EOF'
[Unit]
Description=Orion2 local installed backup timer fixture
[Timer]
OnCalendar=*-*-* 00:00:00
Persistent=true
EOF
chmod 0600 "${UNIT}" "${WORK}/orion2-installed-backup.timer"

python3 - "${ROOT}" "${STAGING_TOOL_SHA}" "${WORK}/tool-identity.json" <<'PY'
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys

sys.path.insert(0, str(Path(sys.argv[1]) / "scripts/test-infra"))
from local_staging_tool_provenance import _canonical_directory, _read_source

root = _canonical_directory(Path(sys.argv[1]), "invalid-staging-tool-root")
head = sys.argv[2]
members = []
for relative in (
    "scripts/deploy/staging-smoke.sh",
    "scripts/deploy/with-staging-tool.sh",
    "scripts/test-infra/local_installed_backup.py",
):
    source = _read_source(root, relative, staging_retry_source=True)
    if not source["executable"]:
        raise SystemExit(f"installed-ops source is not executable: {relative}")
    worktree_blob = subprocess.run(
        ["libra", "hash-object", str(root / relative)],
        check=True, capture_output=True, text=True, timeout=10,
    ).stdout.strip()
    tree = subprocess.run(
        ["libra", "ls-tree", "--format", "%(objectname)", head, relative],
        check=False, capture_output=True, text=True, timeout=10,
    )
    if len(worktree_blob) != 40 or any(c not in "0123456789abcdef" for c in worktree_blob):
        raise SystemExit(f"invalid worktree blob: {relative}")
    source["worktree_blob"] = worktree_blob
    source["head_blob"] = tree.stdout.strip() if tree.returncode == 0 else None
    members.append(source)
body = {"component": "staging-installed-ops", "run_id": os.environ["RUN_ID"],
        "staging_tool_sha": head, "members": members,
        "schema": "orion2.local-installed-tool-identity.v1"}
envelope = {"identity": body, "identity_sha256": hashlib.sha256(
    (json.dumps(body, sort_keys=True, separators=(",", ":")) + "\n").encode()
).hexdigest()}
content = (json.dumps(envelope, sort_keys=True, separators=(",", ":")) + "\n").encode()
path = Path(sys.argv[3])
descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
with os.fdopen(descriptor, "wb") as output:
    output.write(content)
    output.flush()
    os.fsync(output.fileno())
if path.read_bytes() != content:
    raise SystemExit("installed-ops tool identity readback failed")
print("installed-ops local tool identity: worktree blobs and SHA-256 read back")
PY

if [[ -n "${ORION_STAGING_RECORD_ROOT:-}" ]]; then
  mkdir -p "${ORION_STAGING_RECORD_ROOT}"
  "${ROOT}/scripts/test-infra/with-local-staging-source.sh" \
    --root "${ROOT}" --member scripts/deploy/staging-smoke.sh
  SOURCE_RECORD="${ORION_STAGING_RECORD_ROOT}/${RUN_ID}/installed-ops-source-provenance.json"
fi

python3 "${HELPER}" backup --work "${WORK}" --run-id "${RUN_ID}" --backup-id manual-001
python3 "${HELPER}" restore --work "${WORK}" --run-id "${RUN_ID}" --backup-id manual-001
python3 "${HELPER}" timer --work "${WORK}" --run-id "${RUN_ID}" --install "${INSTALL}"
python3 "${HELPER}" restore --work "${WORK}" --run-id "${RUN_ID}" --backup-id timer-001
[[ "$(stat -c '%a' "${INSTALL}")" == "555" ]] || { printf 'installed root is not read-only\n' >&2; exit 1; }
printf 'staging installed-ops ok: staging_tool_sha=%s install=%s source_identity_verified=yes representative_bytes=12288\n' "${STAGING_TOOL_SHA}" "${HELPER}"
