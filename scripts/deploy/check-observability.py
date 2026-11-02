#!/usr/bin/env python3
import os
from pathlib import Path
import shutil
import subprocess
import sys
import uuid

import yaml

ROOT = Path(__file__).resolve().parents[2]
SERVICES = {"postgres", "rustfs", "storage-init", "server", "proxy", "blackbox", "node-exporter", "prometheus", "alertmanager"}
NODE_EXPORTER_IMAGE = "prom/node-exporter:v1.10.2@sha256:3ac34ce007accad95afed72149e0d2b927b7e42fd1c866149b945b84737c62c3"
PROMETHEUS_IMAGE = "prom/prometheus:v3.7.3@sha256:49214755b6153f90a597adcbff0252cc61069f8ab69ce8411285cd4a560e8038"
ALERTMANAGER_IMAGE = "prom/alertmanager:v0.28.1@sha256:27c475db5fb156cab31d5c18a4251ac7ed567746a2483ff264516437a39b15ba"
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
        raise SystemExit("logging configuration must cover exactly the nine stack services")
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


def check_signal_sources():
    compose = yaml.safe_load((ROOT / "deploy" / "compose.yaml").read_text(encoding="utf-8"))
    blackbox = compose["services"]["blackbox"]
    if blackbox.get("network_mode") != "host":
        raise SystemExit("blackbox must use the isolated host-network stack")
    command = blackbox.get("command", [])
    if "--web.listen-address=127.0.0.1:9115" not in command:
        raise SystemExit("blackbox must listen only on loopback 9115")
    if "--config.file=/etc/blackbox.yml" not in command:
        raise SystemExit("blackbox must load the pinned readiness module")
    if "./blackbox.yaml:/etc/blackbox.yml:ro" not in blackbox.get("volumes", []):
        raise SystemExit("blackbox configuration must be mounted read-only")
    module = yaml.safe_load((ROOT / "deploy" / "blackbox.yaml").read_text(encoding="utf-8"))
    ready = module["modules"]["http_loopback_ready"]
    if ready.get("prober") != "http" or ready.get("timeout") != "2s":
        raise SystemExit("readiness module must be a bounded HTTP probe")
    http = ready.get("http", {})
    if http.get("valid_status_codes") != [200] or http.get("method") != "GET":
        raise SystemExit("readiness module must only accept HTTP 200")
    if http.get("no_follow_redirects") is not True:
        raise SystemExit("readiness module must not follow redirects")

    service = (ROOT / "deploy" / "orion-monitor.service").read_text(encoding="utf-8")
    for required in (
        "EnvironmentFile=/etc/orion2/ops.env",
        "ExecStart=${ORION_OPS_ROOT}/current/scripts/deploy/monitor.sh run",
        "Restart=on-failure",
        "MemoryMax=64MiB",
        "ReadWritePaths=${ORION_OPS_ROOT}/current",
    ):
        if required not in service:
            raise SystemExit(f"monitor service is missing: {required}")
    monitor = (ROOT / "scripts" / "deploy" / "monitor.sh").read_text(encoding="utf-8")
    for required in (
        "monitor-signals.jsonl",
        "monitor-signals.tmp",
        "container_exit",
        "container_restart",
        "shutdown_deadline",
        "dependency_kind",
        "docker",
        "events",
        "health-check",
        "--ready",
        '"ss", "-H", "-ltnp"',
        "descendants(pid)",
        "os.replace",
    ):
        if required not in monitor:
            raise SystemExit(f"monitor signal source is missing: {required}")
    for incomplete in ('root / "monitor-signals.prom"', 'root / "monitor-signals.tmp.prom"'):
        if incomplete in monitor:
            raise SystemExit("monitor must not expose an incomplete .prom textfile")
    for forbidden in ("/opt/orion2", "/run/media/", "/home/"):
        if forbidden in monitor or forbidden in service:
            raise SystemExit("monitor paths must use only the approved current root")


def check_textfile_acl():
    monitor = (ROOT / "scripts" / "deploy" / "monitor.sh").read_text(encoding="utf-8")
    for required in (
        "os.chown(directory, 0, 65534)",
        "os.chmod(directory, 0o750)",
        "os.chmod(temporary, 0o640)",
        "os.chown(temporary, 0, 65534)",
    ):
        if required not in monitor:
            raise SystemExit(f"textfile ACL mechanism is missing: {required}")
    smoke = (ROOT / "scripts" / "deploy" / "monitor-smoke.sh").read_text(encoding="utf-8")
    for required in (
        "metadata.st_uid == 0 and metadata.st_gid == 65534",
        "stat.S_IMODE(metadata.st_mode) == 0o750",
        "stat.S_IMODE(metadata.st_mode) == 0o640",
        "--user 65534:65534",
    ):
        if required not in smoke:
            raise SystemExit(f"textfile ACL verification is missing: {required}")


def check_atomic_publish():
    monitor = (ROOT / "scripts" / "deploy" / "monitor.sh").read_text(encoding="utf-8")
    for required in (
        'root / ".orion-monitor.prom.tmp"',
        'root / "orion-monitor.prom"',
        "unapproved field",
        "orion_monitor_snapshot_valid 1",
        "os.replace(temporary, final)",
        "temporary.unlink(missing_ok=True)",
        "finally:",
        "publish_snapshot()",
    ):
        if required not in monitor:
            raise SystemExit(f"atomic publish mechanism is missing: {required}")
    smoke = (ROOT / "scripts" / "deploy" / "monitor-smoke.sh").read_text(encoding="utf-8")
    for required in (
        "threading.Thread",
        "result.returncode != 0",
        "hashlib.sha256",
        "not temporary.exists()",
        "--user 65534:65534",
    ):
        if required not in smoke:
            raise SystemExit(f"atomic publish verification is missing: {required}")


def check_node_exporter():
    compose = yaml.safe_load((ROOT / "deploy" / "compose.yaml").read_text(encoding="utf-8"))
    node = compose["services"]["node-exporter"]
    if node.get("image") != NODE_EXPORTER_IMAGE:
        raise SystemExit("node-exporter must use the pinned digest")
    if node.get("user") != "65534:65534":
        raise SystemExit("node-exporter must run as 65534:65534")
    if node.get("network_mode") != "host":
        raise SystemExit("node-exporter must use the isolated host-network stack")
    if node.get("command") != [
        "--collector.disable-defaults",
        "--collector.textfile",
        "--collector.textfile.directory=/var/lib/orion2/monitor",
        "--web.listen-address=127.0.0.1:9100",
    ]:
        raise SystemExit("node-exporter must enable only textfile on loopback 9100")
    if node.get("volumes") != ["${ORION_OPS_ROOT:-/opt/orion2}/current:/var/lib/orion2/monitor:ro"]:
        raise SystemExit("node-exporter must mount only the textfile directory read-only")
    smoke = (ROOT / "scripts" / "deploy" / "monitor-smoke.sh").read_text(encoding="utf-8")
    for required in (
        "--user 65534:65534",
        "orion2-node-exporter-1",
        'collectors == {"textfile"}',
        'listeners == {"127.0.0.1:9100"}',
        'mount["RW"] is False',
        "--pid container:orion2-node-exporter-1",
        "--cap-add SYS_PTRACE",
    ):
        if required not in smoke:
            raise SystemExit(f"node-exporter runtime verification is missing: {required}")
    check_compose_logging()


def check_stack():
    compose = yaml.safe_load((ROOT / "deploy" / "compose.yaml").read_text(encoding="utf-8"))
    prometheus = compose["services"]["prometheus"]
    if prometheus.get("image") != PROMETHEUS_IMAGE:
        raise SystemExit("Prometheus must use the pinned digest")
    if prometheus.get("user") != "65534:65534" or prometheus.get("network_mode") != "host":
        raise SystemExit("Prometheus must use the approved identity and host network")
    if prometheus.get("command") != [
        "--config.file=/etc/prometheus/prometheus.yml",
        "--storage.tsdb.path=/prometheus",
        "--storage.tsdb.retention.time=7d",
        "--storage.tsdb.retention.size=1GiB",
        "--web.listen-address=127.0.0.1:9090",
    ]:
        raise SystemExit("Prometheus retention and loopback configuration differs")
    if prometheus.get("volumes") != [
        "./prometheus.yaml:/etc/prometheus/prometheus.yml:ro",
        "./alerts.yaml:/etc/prometheus/alerts.yaml:ro",
        "prometheusdata:/prometheus",
    ]:
        raise SystemExit("Prometheus mounts differ from the approved configuration and data volume")
    config = yaml.safe_load((ROOT / "deploy" / "prometheus.yaml").read_text(encoding="utf-8"))
    expected = {
        "global": {"scrape_interval": "5s", "scrape_timeout": "3s"},
        "alerting": {"alertmanagers": [{"static_configs": [{"targets": ["127.0.0.1:9093"]}]}]},
        "rule_files": ["/etc/prometheus/alerts.yaml"],
        "scrape_configs": [
            {
                "job_name": "blackbox",
                "metrics_path": "/probe",
                "params": {
                    "module": ["http_loopback_ready"],
                    "target": ["http://127.0.0.1:8080/v1/ready"],
                },
                "static_configs": [{"targets": ["127.0.0.1:9115"]}],
            },
            {
                "job_name": "node-exporter",
                "metric_relabel_configs": [
                    {
                        "source_labels": ["dependency_kind"],
                        "regex": "database",
                        "target_label": "dependency_kind",
                        "replacement": "db",
                        "action": "replace",
                    },
                    {
                        "source_labels": ["dependency_kind"],
                        "regex": "object_store",
                        "target_label": "dependency_kind",
                        "replacement": "s3",
                        "action": "replace",
                    },
                ],
                "static_configs": [{"targets": ["127.0.0.1:9100"]}],
            },
        ],
    }
    if config != expected:
        raise SystemExit("Prometheus must scrape exactly the approved probe and textfile targets")
    smoke = (ROOT / "scripts" / "deploy" / "monitor-smoke.sh").read_text(encoding="utf-8")
    for required in (
        "/api/v1/targets?state=active",
        "/api/v1/status/flags",
        "check_listener",
        "monitor stack smoke ok",
    ):
        if required not in smoke:
            raise SystemExit(f"Prometheus runtime verification is missing: {required}")
    check_compose_logging()


def check_alert_definitions():
    document = yaml.safe_load((ROOT / "deploy" / "alerts.yaml").read_text(encoding="utf-8"))
    rules = [rule for group in document["groups"] for rule in group["rules"]]
    by_name = {rule["alert"]: rule for rule in rules}
    if set(by_name) != {
        "Orion Database Outage", "Orion S3 Outage", "Orion Startup Failure",
        "Orion Restart Exhaustion", "Orion Readiness Failure", "Orion Shutdown Deadline",
    }:
        raise SystemExit("alert definition set differs")
    expected = {
        "Orion Database Outage": 'increase(orion_monitor_signals_total{type="dependency",dependency_kind="db",status="unavailable"}[5m]) > 0',
        "Orion S3 Outage": 'increase(orion_monitor_signals_total{type="dependency",dependency_kind="s3",status="unavailable"}[5m]) > 0',
        "Orion Startup Failure": 'increase(orion_monitor_signals_total{type="container_exit",status="stopped"}[5m]) > 0',
        "Orion Restart Exhaustion": 'increase(orion_monitor_signals_total{type="container_restart"}[15m]) >= 3',
        "Orion Readiness Failure": "probe_success == 0",
        "Orion Shutdown Deadline": 'increase(orion_monitor_signals_total{type="shutdown_deadline",status="deadline"}[5m]) > 0',
    }
    for name, expression in expected.items():
        rule = by_name[name]
        if rule.get("expr") != expression or not rule.get("for"):
            raise SystemExit(f"{name} expression or pending period differs")
        if rule.get("labels", {}).get("severity") not in {"critical", "warning"}:
            raise SystemExit(f"{name} has no approved severity")
        if not rule.get("annotations", {}).get("recovery", "").strip():
            raise SystemExit(f"{name} has no recovery condition")
    smoke = (ROOT / "scripts" / "deploy" / "alert-smoke.sh").read_text(encoding="utf-8")
    for required in (
        "promtool", "test rules", "Orion Database Outage", "Orion Restart Exhaustion",
        "Orion Readiness Failure", "Orion Shutdown Deadline", "alert definitions smoke ok",
    ):
        if required not in smoke:
            raise SystemExit(f"alert definition verification is missing: {required}")
    check_stack()


def check_notify():
    compose = yaml.safe_load((ROOT / "deploy" / "compose.yaml").read_text(encoding="utf-8"))
    service = compose["services"]["alertmanager"]
    if service.get("image") != ALERTMANAGER_IMAGE:
        raise SystemExit("Alertmanager must use the pinned digest")
    if service.get("user") != "65534:65534" or service.get("network_mode") != "host":
        raise SystemExit("Alertmanager identity or network differs")
    if service.get("entrypoint") != ["/bin/sh", "-ec"]:
        raise SystemExit("Alertmanager must render its configuration from the protected secret file")
    if service.get("environment") != {"ORION_ALERT_WEBHOOK_URL_FILE": "/run/secrets/orion_alert_webhook_url"}:
        raise SystemExit("Alertmanager must accept only the webhook secret file")
    command = service.get("command", [])
    if len(command) != 1:
        raise SystemExit("Alertmanager startup command must be a single bounded renderer")
    for required in (
        'ENVIRON["ORION_ALERT_WEBHOOK_URL_FILE"]',
        "getline url < path",
        "umask 077",
        "substr($0, 1, offset - 1), url",
        "--web.listen-address=127.0.0.1:9093",
        "--cluster.listen-address=",
    ):
        if required not in command[0]:
            raise SystemExit(f"Alertmanager renderer is missing: {required}")
    if "awk -v url=" in command[0] or "webhook=" in command[0]:
        raise SystemExit("Alertmanager webhook must not be copied into a command-line argument")
    if service.get("volumes") != [
        "./alertmanager.yaml:/etc/alertmanager/alertmanager.template.yml:ro",
        "${ORION_SECRET_DIR:-/etc/orion2/secrets}:/run/secrets:ro",
        "alertmanagerdata:/alertmanager",
    ]:
        raise SystemExit("Alertmanager mounts differ from the protected template, secret and data paths")
    config = yaml.safe_load((ROOT / "deploy" / "alertmanager.yaml").read_text(encoding="utf-8"))
    expected = {
        "route": {
            "receiver": "orion2-webhook",
            "group_by": ["alertname"],
            "group_wait": "0s",
            "group_interval": "1s",
            "repeat_interval": "1m",
        },
        "receivers": [{
            "name": "orion2-webhook",
            "webhook_configs": [{
                "url": "__ORION_ALERT_WEBHOOK_URL__",
                "send_resolved": True,
                "timeout": "5s",
            }],
        }],
    }
    if config != expected:
        raise SystemExit("Alertmanager route, payload or resolved-notification configuration differs")
    smoke = (ROOT / "scripts" / "deploy" / "alert-smoke.sh").read_text(encoding="utf-8")
    for required in (
        "wait_notification firing",
        "wait_notification resolved",
        "notifications.jsonl",
        "alertmanager listener ok",
        'listeners == {"127.0.0.1:9093"}',
    ):
        if required not in smoke:
            raise SystemExit(f"Alertmanager runtime verification is missing: {required}")
    check_alert_definitions()


def main():
    if len(sys.argv) != 2 or sys.argv[1] not in ("logs", "signals", "textfile", "publish", "node", "stack", "alerts", "notify"):
        raise SystemExit("usage: scripts/deploy/check-observability.py logs|signals|textfile|publish|node|stack|alerts|notify")
    if sys.argv[1] == "logs":
        check_compose_logging()
        check_rotation()
        print("observability logs ok")
    elif sys.argv[1] == "signals":
        check_compose_logging()
        check_signal_sources()
        print("observability signals ok")
    elif sys.argv[1] == "textfile":
        check_textfile_acl()
        print("observability textfile ok")
    elif sys.argv[1] == "publish":
        check_atomic_publish()
        print("observability publish ok")
    elif sys.argv[1] == "node":
        check_node_exporter()
        print("observability node ok")
    elif sys.argv[1] == "stack":
        check_stack()
        print("observability stack ok")
    elif sys.argv[1] == "alerts":
        check_alert_definitions()
        print("observability alerts ok")
    else:
        check_notify()
        print("observability notify ok")


if __name__ == "__main__":
    main()
