#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "${ROOT}"

DIR="${1:-}"
if [[ -z "${DIR}" ]]; then
  echo "usage: scripts/ci/check-evidence.sh artifacts/pt01/<RUN_ID>" >&2
  exit 1
fi
if [[ ! -d "${DIR}" ]]; then
  echo "missing evidence directory ${DIR}" >&2
  exit 1
fi

python3 - "${ROOT}" "${DIR}" <<'PY'
from __future__ import annotations

import json
import re
import sys
from pathlib import Path

root = Path(sys.argv[1])
directory = Path(sys.argv[2])
errors: list[str] = []

required_files = [
    "source_sha.txt",
    "rustc.txt",
    "toolchain.txt",
    "workflow_url.txt",
    "case_counts.json",
]
for name in required_files:
    if not (directory / name).is_file():
        errors.append(f"missing {name}")

sha = (directory / "source_sha.txt").read_text(encoding="utf-8").strip() if (directory / "source_sha.txt").is_file() else ""
if not re.fullmatch(r"[0-9a-f]{40}", sha):
    errors.append("source SHA must be a 40-character hex digest")

rustc = (directory / "rustc.txt").read_text(encoding="utf-8") if (directory / "rustc.txt").is_file() else ""
if "1.98.0" not in rustc:
    errors.append("rustc evidence must record pinned 1.98.0")

required_targets = [
    "bootstrap",
    "wire_fixtures",
    "schema_snapshot",
    "rejection_cases",
    "contract_harness",
    "fake_worker",
    "fake_vm",
    "blackbox",
    "infra_harness",
    "migrate",
    "tasks",
    "leases",
    "target_status",
    "images",
    "log_cursor",
    "crash_windows",
    "forward_upgrade",
    "source_binding",
    "cancel_and_lock_order",
    "log_lease",
    "append",
    "hub",
    "resume",
    "rustfs",
    "http",
    "task_source_binding",
    "task_cancel",
    "ws",
    "ws_ack",
    "ws_output",
    "sse",
    "targets",
    "janitor",
    "app_state",
    "production_bootstrap",
    "production_healthcheck",
    "staging_worker",
    "coordinator_lifecycle",
    "fake_buck2_flow",
]
min_passed = {
    "source_binding": 3,
    "cancel_and_lock_order": 4,
    "task_source_binding": 3,
    "task_cancel": 4,
    "coordinator_lifecycle": 3,
    "fake_buck2_flow": 1,
}
counts = {}
counts_path = directory / "case_counts.json"
if counts_path.is_file():
    counts = json.loads(counts_path.read_text(encoding="utf-8"))
for name in required_targets:
    entry = counts.get(name)
    required_min = min_passed.get(name, 1)
    if not isinstance(entry, dict) or int(entry.get("passed", 0)) < required_min:
        errors.append(f"{name} case count must be >= {required_min}")
    elif entry.get("status") != "ok":
        errors.append(f"{name} status is not ok")
    elif int(entry.get("failed", 0)) != 0:
        errors.append(f"{name} has failures")

url = (directory / "workflow_url.txt").read_text(encoding="utf-8").strip() if (directory / "workflow_url.txt").is_file() else ""
if not url:
    errors.append("workflow URL missing")
if "GITHUB_ACTIONS" in __import__("os").environ:
    if not re.search(r"https://github.com/.+/actions/runs/[0-9]+", url):
        errors.append("remote CI must record a GitHub Actions run URL")

forbidden = [
    "orion2-test-only-pg-password",
    "orion2testaccess",
    "orion2testsecret12",
    "pt01-fixture-secret-value",
    "BEGIN RSA",
    "BEGIN PRIVATE KEY",
    "aws_secret",
]
example = root / ".env.test.example"
if example.is_file():
    for line in example.read_text(encoding="utf-8").splitlines():
        if "=" in line and not line.startswith("#"):
            value = line.split("=", 1)[1]
            if value:
                forbidden.append(value)

for path in directory.rglob("*"):
    if not path.is_file():
        continue
    if path.name == ".env.test":
        errors.append("must not store .env.test in artifacts")
        continue
    text = path.read_text(encoding="utf-8", errors="replace")
    for token in forbidden:
        if token and token in text:
            errors.append(f"{path.relative_to(directory)} contains secret or raw credential {token!r}")

if errors:
    print("evidence check failed:", file=sys.stderr)
    for item in errors:
        print(f"- {item}", file=sys.stderr)
    raise SystemExit(1)
print("evidence ok")
PY
