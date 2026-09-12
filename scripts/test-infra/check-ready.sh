#!/usr/bin/env bash
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/common.sh"

load_env_test
load_manifest
verify_ownership
wait_for_service_healthy postgres
wait_for_service_healthy rustfs
wait_for_service_healthy rustfs-init
python3 - "${MANIFEST_FILE}" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1], encoding="utf-8"))
assert doc["postgres"]["host"] == "127.0.0.1"
assert doc["rustfs"]["internal_endpoint"] == "http://rustfs:9000"
assert doc["rustfs"]["prefix"] == f"run/{doc['run_id']}"
assert "password" not in json.dumps(doc).lower()
print("ready", doc["run_id"])
PY
