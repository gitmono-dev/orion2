#!/usr/bin/env bash
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/common.sh"

load_env_test
load_manifest
verify_ownership
begin_deadline
wait_for_service_healthy postgres
wait_for_service_healthy rustfs
wait_for_service_healthy rustfs-init
python3 - "${MANIFEST_FILE}" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1], encoding="utf-8"))
assert doc["postgres"]["host"] == "127.0.0.1"
assert doc["rustfs"]["endpoint"].startswith("http://127.0.0.1:")
assert "internal_endpoint" not in doc["rustfs"]
assert doc["rustfs"]["prefix"] == f"run/{doc['run_id']}"
blob = json.dumps(doc).lower()
assert "password" not in blob
assert "secret" not in blob
print("ready", doc["run_id"])
PY
