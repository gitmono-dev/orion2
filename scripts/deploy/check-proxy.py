#!/usr/bin/env python3
import json
import os
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
COMPOSE = ROOT / "deploy" / "compose.yaml"
NGINX = ROOT / "deploy" / "nginx.conf"
EXPECTED_IMAGES = {
    "postgres": "postgres:15-alpine@sha256:fe0737ba566a2c5b2a28f34433c0a423261900ec17b9bf7ad115e1aae7e57f1b",
    "rustfs": "rustfs/rustfs@sha256:84ce557a0245a06a9aae5516f55ee0f007fca78d41df356f419306fdc0cb168c",
    "storage-init": "rustfs/rc:v0.1.36@sha256:ab024bfebee49a750ce886b4c70963ccd9ddaa03f491704a90710641d7a26699",
    "proxy": "nginx:1.29.3-alpine@sha256:b3c656d55d7ad751196f21b7fd2e8d4da9cb430e32f646adcf92441b72f82b14",
}
EXPECTED_LOCATIONS = {
    "location = /v1/health {",
    "location = /v1/tasks {",
    "location ^~ /v1/tasks/ {",
    "location ~ ^/v1/attempts/[A-Za-z0-9._-]+/(logs|targets)$ {",
    "location = /v1/workers {",
    "location = /v1/ready {",
    "location / {",
}


def validate(compose_text, nginx_text):
    if "name: orion2" not in compose_text:
        raise ValueError("project name must be orion2")
    if compose_text.count("network_mode: host") != 5 or "network_mode: bridge" in compose_text:
        raise ValueError("all five services must use host networking")
    if re.search(r"^\s+ports:", compose_text, re.MULTILINE):
        raise ValueError("bridge port publishing is forbidden")
    for service, image in EXPECTED_IMAGES.items():
        if compose_text.count(image) != 1:
            raise ValueError(f"{service} must use its pinned digest")
    if "ORION_SERVER_IMAGE" not in compose_text or "must be an immutable digest" not in compose_text:
        raise ValueError("server image must require an immutable digest")
    bootstrap_mount = "../scripts/deploy/bootstrap-storage.sh:/opt/orion2/bootstrap-storage.sh:ro"
    if compose_text.count(bootstrap_mount) != 1 or not (ROOT / "scripts" / "deploy" / "bootstrap-storage.sh").is_file():
        raise ValueError("storage bootstrap mount must resolve to the tracked script")
    for setting in ("listen_addresses=127.0.0.1", "RUSTFS_ADDRESS: 127.0.0.1:9000", "ORION_LISTEN: 127.0.0.1:8080"):
        if setting not in compose_text:
            raise ValueError(f"missing loopback setting: {setting}")
    locations = re.findall(r"^\s+(location[^\n]+\{)$", nginx_text, re.MULTILINE)
    if set(locations) != EXPECTED_LOCATIONS or len(locations) != len(EXPECTED_LOCATIONS):
        raise ValueError("proxy allowlist differs from the approved routes")
    if nginx_text.count("proxy_pass http://127.0.0.1:8080;") != 5:
        raise ValueError("only five allowlist blocks may proxy")
    if "access_log off;" not in nginx_text or "listen ${ORION_PROXY_LISTEN};" not in nginx_text:
        raise ValueError("proxy logging or approved listen configuration is invalid")


def require_rejected(compose_text, nginx_text):
    try:
        validate(compose_text, nginx_text)
    except ValueError:
        return
    raise SystemExit("invalid topology fixture was accepted")


def main():
    if sys.argv[1:] != ["topology"]:
        raise SystemExit("usage: scripts/deploy/check-proxy.py topology")
    compose_text = COMPOSE.read_text(encoding="utf-8")
    nginx_text = NGINX.read_text(encoding="utf-8")
    validate(compose_text, nginx_text)
    require_rejected(compose_text.replace("network_mode: host", "network_mode: bridge", 1), nginx_text)
    require_rejected(compose_text.replace("sha256:b3c656d55d7ad751196f21b7fd2e8d4da9cb430e32f646adcf92441b72f82b14", "latest"), nginx_text)
    require_rejected(compose_text.replace("../scripts/deploy/bootstrap-storage.sh", "./missing-bootstrap.sh", 1), nginx_text)
    require_rejected(compose_text, nginx_text.replace("/v1/health", "/v1/ready", 1))
    environment = os.environ.copy()
    environment.update(
        {
            "ORION_PROXY_LISTEN": "127.0.0.1:8081",
            "ORION_SERVER_IMAGE": "example.invalid/orion2@sha256:" + "0" * 64,
            "ORION_STORAGE_ADMIN_ACCESS_KEY": "offline-fixture-not-a-secret",
            "ORION_STORAGE_ADMIN_SECRET_KEY": "offline-fixture-not-a-secret",
        }
    )
    rendered = subprocess.run(
        ["docker", "compose", "-f", str(COMPOSE), "config", "--format", "json"],
        cwd=ROOT,
        env=environment,
        capture_output=True,
        text=True,
        check=True,
    )
    config = json.loads(rendered.stdout)
    if config["name"] != "orion2" or config["services"]["server"]["image"] != environment["ORION_SERVER_IMAGE"]:
        raise SystemExit("rendered project or immutable server image differs")
    if any(service.get("network_mode") != "host" for service in config["services"].values()):
        raise SystemExit("rendered service does not use host networking")
    print("proxy topology ok")


if __name__ == "__main__":
    main()
