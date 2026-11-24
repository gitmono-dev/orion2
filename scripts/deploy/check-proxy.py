#!/usr/bin/env python3
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[2]
COMPOSE = ROOT / "deploy" / "compose.yaml"
NGINX = ROOT / "deploy" / "nginx.conf"
EXPECTED_IMAGES = {
    "postgres": "postgres:15-alpine@sha256:fe0737ba566a2c5b2a28f34433c0a423261900ec17b9bf7ad115e1aae7e57f1b",
    "rustfs": "rustfs/rustfs@sha256:84ce557a0245a06a9aae5516f55ee0f007fca78d41df356f419306fdc0cb168c",
    "storage-init": "rustfs/rc:v0.1.36@sha256:ab024bfebee49a750ce886b4c70963ccd9ddaa03f491704a90710641d7a26699",
    "proxy": "nginx:1.29.3-alpine@sha256:b3c656d55d7ad751196f21b7fd2e8d4da9cb430e32f646adcf92441b72f82b14",
    "blackbox": "prom/blackbox-exporter:v0.27.0@sha256:a50c4c0eda297baa1678cd4dc4712a67fdea713b832d43ce7fcc5f9bea05094d",
    "node-exporter": "prom/node-exporter:v1.10.2@sha256:3ac34ce007accad95afed72149e0d2b927b7e42fd1c866149b945b84737c62c3",
    "prometheus": "prom/prometheus:v3.7.3@sha256:49214755b6153f90a597adcbff0252cc61069f8ab69ce8411285cd4a560e8038",
    "alertmanager": "prom/alertmanager:v0.28.1@sha256:27c475db5fb156cab31d5c18a4251ac7ed567746a2483ff264516437a39b15ba",
}
EXPECTED_LOCATIONS = {
    "location = /v1/health {",
    "location = /v1/tasks {",
    "location ^~ /v1/tasks/ {",
    "location ~ ^/v1/attempts/[A-Za-z0-9._-]+/logs$ {",
    "location ~ ^/v1/attempts/[A-Za-z0-9._-]+/targets$ {",
    "location = /v1/workers {",
    "location = /v1/workers/status {",
    "location = /v1/integrations/mega2/cl-webhooks {",
    "location = /v1/integrations/mega2/outbox/redrive {",
    "location = /v1/ready {",
    "location / {",
}


def validate(compose_text, nginx_text):
    if "name: orion2" not in compose_text:
        raise ValueError("project name must be orion2")
    if compose_text.count("network_mode: host") != 9 or "network_mode: bridge" in compose_text:
        raise ValueError("all nine services must use host networking")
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
    if nginx_text.count("proxy_pass http://127.0.0.1:8080;") != 9:
        raise ValueError("only nine allowlist blocks may proxy")
    if "access_log off;" not in nginx_text:
        raise ValueError("proxy access logging must be disabled")
    validate_tls_profile(compose_text, nginx_text)
    validate_forwarding_profile(nginx_text)


def validate_tls_profile(compose_text, nginx_text):
    compose_settings = (
        "ORION_PROXY_SERVER_NAME: ${ORION_PROXY_SERVER_NAME:?approved TLS server name required}",
        "ORION_PROXY_SOURCE_CIDR: ${ORION_PROXY_SOURCE_CIDR:?approved private source CIDR required}",
        "ORION_PROXY_TLS_CERT_FILE: /run/secrets/orion_proxy_tls.crt",
        "ORION_PROXY_TLS_KEY_FILE: /run/secrets/orion_proxy_tls.key",
    )
    for setting in compose_settings:
        if setting not in compose_text:
            raise ValueError(f"missing proxy TLS setting: {setting}")
    secret_mount = "${ORION_SECRET_DIR:-/etc/orion2/secrets}:/run/secrets:ro"
    if compose_text.count(secret_mount) != 5:
        raise ValueError("all secret consumers including proxy must mount the secret directory read-only")
    directives = (
        "listen ${ORION_PROXY_LISTEN} ssl;",
        "server_name ${ORION_PROXY_SERVER_NAME};",
        "ssl_certificate ${ORION_PROXY_TLS_CERT_FILE};",
        "ssl_certificate_key ${ORION_PROXY_TLS_KEY_FILE};",
        "ssl_protocols TLSv1.2 TLSv1.3;",
        "ssl_session_cache off;",
        "allow ${ORION_PROXY_SOURCE_CIDR};",
        "deny all;",
        'if ($host != "${ORION_PROXY_SERVER_NAME}") { return 444; }',
    )
    for directive in directives:
        if nginx_text.count(directive) != 1:
            raise ValueError(f"proxy TLS directive is missing or duplicated: {directive}")
    if "server_name _;" in nginx_text or "allow all;" in nginx_text:
        raise ValueError("proxy must not allow an arbitrary Host or source")


def validate_forwarding_profile(nginx_text):
    directives = (
        "map $http_upgrade $connection_upgrade {",
        "default upgrade;",
        "'' close;",
        "proxy_http_version 1.1;",
        "proxy_set_header Authorization $http_authorization;",
        "proxy_set_header X-Request-Id $http_x_request_id;",
        "proxy_set_header Last-Event-ID $http_last_event_id;",
        "proxy_set_header X-Mega-Event $http_x_mega_event;",
        "proxy_set_header X-Mega-Event-Id $http_x_mega_event_id;",
        "proxy_set_header X-Mega-Timestamp $http_x_mega_timestamp;",
        "proxy_set_header X-Mega-Signature-V2 $http_x_mega_signature_v2;",
        "proxy_set_header X-Mega-Signature $http_x_mega_signature;",
        "proxy_set_header Upgrade $http_upgrade;",
        "proxy_set_header Connection $connection_upgrade;",
        "proxy_buffering off;",
    )
    for directive in directives:
        if nginx_text.count(directive) != 1:
            raise ValueError(f"proxy forwarding directive is missing or duplicated: {directive}")
    if nginx_text.count("proxy_read_timeout 60s;") != 2:
        raise ValueError("SSE and worker locations must each have a 60-second read timeout")
    if "access_log on;" in nginx_text or "error_log stderr debug;" in nginx_text:
        raise ValueError("proxy forwarding must not log credentials or payloads")


def require_rejected(compose_text, nginx_text):
    try:
        validate(compose_text, nginx_text)
    except ValueError:
        return
    raise SystemExit("invalid topology fixture was accepted")


def topology():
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
            "ORION_PROXY_SERVER_NAME": "orion2.internal",
            "ORION_PROXY_SOURCE_CIDR": "192.168.1.0/24",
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
    proxy = config["services"]["proxy"]
    if proxy["environment"].get("ORION_PROXY_SOURCE_CIDR") != "192.168.1.0/24":
        raise SystemExit("rendered proxy source CIDR differs")
    print("proxy topology ok")


def tls():
    compose_text = COMPOSE.read_text(encoding="utf-8")
    nginx_text = NGINX.read_text(encoding="utf-8")
    validate(compose_text, nginx_text)
    require_rejected(compose_text, nginx_text.replace("ssl_protocols TLSv1.2 TLSv1.3;", "ssl_protocols TLSv1;"))
    require_rejected(compose_text, nginx_text.replace("allow ${ORION_PROXY_SOURCE_CIDR};", "allow all;"))
    require_rejected(compose_text, nginx_text.replace('if ($host != "${ORION_PROXY_SERVER_NAME}") { return 444; }', ""))
    require_rejected(compose_text, nginx_text.replace("listen ${ORION_PROXY_LISTEN} ssl;", "listen ${ORION_PROXY_LISTEN};"))
    subprocess.run(
        ["bash", "-n", str(ROOT / "scripts" / "deploy" / "gen-test-ca.sh"), str(ROOT / "scripts" / "deploy" / "proxy-smoke.sh")],
        cwd=ROOT,
        check=True,
    )
    run_id = f"check-prd53-{os.getpid()}"
    environment = os.environ.copy()
    with tempfile.TemporaryDirectory(prefix=f"{run_id}-", dir=ROOT / "target" / "tmp") as temporary:
        work = Path(temporary)
        environment["RUN_ID"] = work.name

        def generate(name, days=1):
            output = work / name
            result = subprocess.run(
                [
                    str(ROOT / "scripts" / "deploy" / "gen-test-ca.sh"),
                    "--output", str(output), "--ca-dir", str(work / "ca"),
                    "--days", str(days), "--name", "orion2.internal", "--ip", "192.168.1.30",
                ],
                cwd=ROOT,
                env=environment,
                capture_output=True,
                text=True,
                check=False,
            )
            if result.returncode != 0:
                raise SystemExit(f"test certificate generation failed: {result.stderr}")
            return output

        def preflight(directory, ntp):
            return subprocess.run(
                [
                    str(ROOT / "scripts" / "deploy" / "proxy-smoke.sh"), "preflight",
                    "--cert", str(directory / "server.crt"), "--key", str(directory / "server.key"),
                    "--ca", str(work / "ca" / "ca.crt"), "--fixture-ntp", ntp,
                ],
                cwd=ROOT,
                env=environment,
                capture_output=True,
                check=False,
            )

        valid = generate("valid")
        if preflight(valid, "yes").returncode != 0:
            raise SystemExit("valid certificate or synchronized NTP was rejected")
        expired = generate("expired", days=0)
        if preflight(expired, "yes").returncode == 0:
            raise SystemExit("expired certificate was accepted")
        bad_permissions = generate("bad-permissions")
        (bad_permissions / "server.key").chmod(0o644)
        if preflight(bad_permissions, "yes").returncode == 0:
            raise SystemExit("group-readable private key was accepted")
        if preflight(valid, "no").returncode == 0:
            raise SystemExit("unsynchronized NTP was accepted")
    print("proxy tls ok")


def forwarding():
    nginx_text = NGINX.read_text(encoding="utf-8")
    compose_text = COMPOSE.read_text(encoding="utf-8")
    validate(compose_text, nginx_text)
    for directive in (
        "proxy_set_header Authorization $http_authorization;",
        "proxy_set_header X-Request-Id $http_x_request_id;",
        "proxy_set_header Last-Event-ID $http_last_event_id;",
        "proxy_set_header X-Mega-Event $http_x_mega_event;",
        "proxy_set_header X-Mega-Event-Id $http_x_mega_event_id;",
        "proxy_set_header X-Mega-Timestamp $http_x_mega_timestamp;",
        "proxy_set_header X-Mega-Signature-V2 $http_x_mega_signature_v2;",
        "proxy_set_header X-Mega-Signature $http_x_mega_signature;",
        "proxy_set_header Upgrade $http_upgrade;",
        "proxy_set_header Connection $connection_upgrade;",
        "proxy_buffering off;",
        "proxy_read_timeout 60s;",
    ):
        require_rejected(compose_text, nginx_text.replace(directive, ""))
    require_rejected(compose_text, nginx_text.replace("access_log off;", "access_log on;"))
    subprocess.run(["bash", "-n", str(ROOT / "scripts" / "deploy" / "proxy-smoke.sh")], cwd=ROOT, check=True)
    print("proxy forwarding ok")


def main():
    if sys.argv[1:] == ["topology"]:
        topology()
    elif sys.argv[1:] == ["tls"]:
        tls()
    elif sys.argv[1:] == ["forwarding"]:
        forwarding()
    else:
        raise SystemExit("usage: scripts/deploy/check-proxy.py topology|tls|forwarding")


if __name__ == "__main__":
    main()
