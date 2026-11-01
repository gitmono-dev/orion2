#!/usr/bin/env python3
import os
from pathlib import Path
import shutil
import subprocess
import sys
import uuid

import yaml

ROOT = Path(__file__).resolve().parents[2]
SERVICES = {"postgres", "rustfs", "storage-init", "server", "proxy"}
NGINX_IMAGE = "nginx:1.29.3-alpine@sha256:b3c656d55d7ad751196f21b7fd2e8d4da9cb430e32f646adcf92441b72f82b14"


def check_compose_logging():
    environment = os.environ.copy()
    environment.update(
        {
            "ORION_SERVER_IMAGE": "example.invalid/orion2@sha256:" + "0" * 64,
            "ORION_STORAGE_ADMIN_ACCESS_KEY": "offline-fixture-not-a-secret",
            "ORION_STORAGE_ADMIN_SECRET_KEY": "offline-fixture-not-a-secret",
            "ORION_PROXY_LISTEN": "127.0.0.1:8081",
            "ORION_PROXY_SERVER_NAME": "orion2.internal",
            "ORION_PROXY_SOURCE_CIDR": "192.168.1.0/24",
        }
    )
    result = subprocess.run(
        ["docker", "compose", "-f", str(ROOT / "deploy" / "compose.yaml"), "config", "--no-interpolate"],
        cwd=ROOT,
        env=environment,
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    document = yaml.safe_load(result.stdout)
    services = document.get("services", {})
    if set(services) != SERVICES:
        raise SystemExit("logging overlay must cover exactly the five stack services")
    for name, service in services.items():
        logging = service.get("logging", {})
        if logging.get("driver") != "local":
            raise SystemExit(f"{name} must use the local log driver")
        options = logging.get("options", {})
        if options.get("max-size") != "20m" or options.get("max-file") != "5":
            raise SystemExit(f"{name} must retain five 20MiB log files")


def check_rotation():
    if shutil.which("docker") is None:
        raise SystemExit("Docker is required for the rotation check")
    suffix = uuid.uuid4().hex[:12]
    container = f"orion2-log-rotation-{suffix}"
    command = (
        "awk 'BEGIN { for (i = 0; i < 2500; i++) "
        "printf \"{\\\"request_id\\\":\\\"req-rotation\\\",\\\"route\\\":\\\"/v1/ready\\\","
        "\\\"status\\\":200,\\\"duration_ms\\\":1,\\\"dependency_kind\\\":\\\"readiness\\\","
        "\\\"padding\\\":\\\"%0900d\\\"}\\n\", i }'"
    )
    try:
        subprocess.run(
            [
                "docker",
                "run",
                "--name",
                container,
                "--label",
                f"orion2.test.run_id=observability-{suffix}",
                "--label",
                "orion2.test.owner=pt01-03",
                "--log-driver",
                "local",
                "--log-opt",
                "max-size=1m",
                "--log-opt",
                "max-file=2",
                NGINX_IMAGE,
                "/bin/sh",
                "-c",
                command,
            ],
            cwd=ROOT,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            text=True,
            check=True,
            timeout=90,
        )
        inspected = subprocess.run(
            ["docker", "inspect", "--format", "{{.Id}}", container],
            capture_output=True,
            text=True,
            check=True,
            timeout=10,
        )
        docker_root = subprocess.run(
            ["docker", "info", "--format", "{{.DockerRootDir}}"],
            capture_output=True,
            text=True,
            check=True,
            timeout=10,
        )
        log_path = (
            Path(docker_root.stdout.strip())
            / "containers"
            / inspected.stdout.strip()
            / "local-logs"
            / "container.log"
        )
        if not log_path.is_absolute() or log_path.name != "container.log":
            raise SystemExit("Docker returned an invalid local log path")
        inspection_command = (
            "set -eu; "
            "set -- /orion2-log/container.log*; "
            "[ \"$#\" -eq 2 ]; "
            "for file do [ \"$(wc -c < \"$file\")\" -le 1100000 ]; done; "
            "gzip -t /orion2-log/container.log.1.gz"
        )
        try:
            subprocess.run(
                [
                    "docker",
                    "run",
                    "--rm",
                    "--volume",
                    f"{log_path.parent}:/orion2-log:ro",
                    NGINX_IMAGE,
                    "/bin/sh",
                    "-c",
                    inspection_command,
                ],
                capture_output=True,
                text=True,
                check=True,
                timeout=30,
            )
        except subprocess.CalledProcessError:
            raise SystemExit("rotated log files are not readable or do not match the fixture") from None
        docker_logs = subprocess.run(
            ["docker", "logs", container],
            capture_output=True,
            text=True,
            check=True,
            timeout=10,
        )
        if '"request_id":"req-rotation"' not in docker_logs.stdout:
            raise SystemExit("structured log sample is missing")
        lines = len(docker_logs.stdout.splitlines())
        if not 0 < lines < 2500:
            raise SystemExit("rotation did not discard older log records")
    finally:
        subprocess.run(
            ["docker", "rm", "-f", container],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
            timeout=10,
        )


def main():
    if len(sys.argv) != 2 or sys.argv[1] != "logs":
        raise SystemExit("usage: scripts/deploy/check-observability.py logs")
    check_compose_logging()
    check_rotation()
    print("observability logs ok")


if __name__ == "__main__":
    main()
