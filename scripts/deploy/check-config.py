#!/usr/bin/env python3
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
TEMPLATE = ROOT / "deploy" / "orion-server.env.example"
MODE = sys.argv[1] if len(sys.argv) == 2 else "default"
if len(sys.argv) > 2 or MODE not in {"default", "rotation"}:
    raise SystemExit("usage: scripts/deploy/check-config.py [rotation]")
REQUIRED = {
    "ORION_LISTEN",
    "ORION_S3_ENDPOINT",
    "ORION_S3_BUCKET",
    "ORION_DB_MAX_CONNECTIONS",
    "ORION_MIGRATION_TIMEOUT_SECONDS",
    "ORION_SHUTDOWN_TIMEOUT_SECONDS",
    "ORION_LOCK_KEY",
    "ORION_JWT_ISSUER",
    "ORION_JWT_AUDIENCE",
    "ORION_JWT_CURRENT_KEY_ID",
    "ORION_DATABASE_URL_FILE",
    "ORION_JWT_HMAC_SECRET_FILE",
    "ORION_S3_ACCESS_KEY_ID_FILE",
    "ORION_S3_SECRET_ACCESS_KEY_FILE",
}
DIRECT_SECRETS = {
    "ORION_DATABASE_URL",
    "ORION_JWT_HMAC_SECRET",
    "ORION_JWT_PREVIOUS_HMAC_SECRET",
    "ORION_S3_ACCESS_KEY_ID",
    "ORION_S3_SECRET_ACCESS_KEY",
}

values = {}
for line in TEMPLATE.read_text(encoding="utf-8").splitlines():
    if not line or line.startswith("#"):
        continue
    if any(token in line for token in ("$(", "`", "eval ")):
        raise SystemExit("template must not execute shell code")
    key, separator, value = line.partition("=")
    if not separator or not value or key in values:
        raise SystemExit(f"invalid template entry: {key}")
    values[key] = value

missing = sorted(REQUIRED - values.keys())
if missing:
    raise SystemExit(f"missing template keys: {', '.join(missing)}")
forbidden = sorted(DIRECT_SECRETS & values.keys())
if forbidden:
    raise SystemExit(f"plaintext secrets are forbidden: {', '.join(forbidden)}")
for key in sorted(REQUIRED):
    if key.endswith("_FILE") and not values[key].startswith("/"):
        raise SystemExit(f"secret file must be absolute: {key}")
max_connections = int(values["ORION_DB_MAX_CONNECTIONS"])
if not 2 <= max_connections <= 50:
    raise SystemExit("ORION_DB_MAX_CONNECTIONS must be 2..=50")
if max_connections != 10:
    raise SystemExit("default DB pool must be 10")

command = ["cargo", "test", "-p", "orion-server", "--lib"]
if MODE == "rotation":
    command.append("prd51_")
    documentation = (ROOT / "docs" / "operations" / "server.md").read_text(
        encoding="utf-8"
    )
    for phrase in ("two login roles", "two storage identities", "does not hot-reload"):
        if phrase not in documentation:
            raise SystemExit(f"rotation documentation is missing: {phrase}")
subprocess.run(command, cwd=ROOT, check=True)
print(f"config {MODE} ok")
