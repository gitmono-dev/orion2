#!/usr/bin/env bash
set -euo pipefail
umask 077

MODE="${1:-run}"
if [[ "$#" -gt 0 ]]; then
  shift
fi
OPS_ENV="${ORION_MONITOR_OPS_ENV:-/etc/orion2/ops.env}"
[[ -f "${OPS_ENV}" ]] || { printf 'monitor ops.env is missing\n' >&2; exit 1; }
source "${OPS_ENV}"
: "${ORION_OPS_ROOT:?ORION_OPS_ROOT is required}"
export ORION_MONITOR_ROOT="${ORION_OPS_ROOT}/current"

case "${MODE}" in
  signals)
    python3 - <<'PY'
import json
import os
from pathlib import Path
import time

root = Path(os.environ["ORION_MONITOR_ROOT"])
root.mkdir(parents=True, exist_ok=True)
if os.geteuid() == 0:
    for directory in (root, root.parent):
        os.chown(directory, 0, 65534)
        os.chmod(directory, 0o750)
fixture = Path(os.environ["ORION_MONITOR_FIXTURE"])
if not fixture.is_file() or fixture.is_symlink():
    raise SystemExit("monitor fixture must be a regular non-symlink file")
events = json.loads(fixture.read_text(encoding="utf-8"))
if not isinstance(events, list) or not events or len(events) > 64:
    raise SystemExit("monitor fixture must contain 1..64 events")
services = {"postgres", "rustfs", "storage-init", "server", "proxy", "blackbox"}
types = {"probe", "container_exit", "container_restart", "shutdown_deadline", "dependency"}
statuses = {"ok", "stopped", "degraded", "deadline", "available", "unavailable"}
kinds = {"readiness", "database", "object_store", "none"}
state = root / "monitor-signals.jsonl"
records = []
for event in events:
    if not isinstance(event, dict) or event.get("type") not in types:
        raise SystemExit("monitor event type is not approved")
    if event.get("service") not in services or event.get("status") not in statuses:
        raise SystemExit("monitor event identity is not approved")
    kind = event.get("dependency_kind")
    if kind is not None and kind not in kinds:
        raise SystemExit("dependency_kind is not approved")
    record = {
        "type": event["type"],
        "service": event["service"],
        "status": event["status"],
        "recorded_at": int(time.time()),
    }
    if kind is not None:
        record["dependency_kind"] = kind
    records.append(record)
records = records[-64:]
temporary = root / "monitor-signals.tmp"
with open(temporary, "w", encoding="utf-8") as output:
    for record in records:
        output.write(json.dumps(record, sort_keys=True, separators=(",", ":")) + "\n")
os.chmod(temporary, 0o640)
if os.geteuid() == 0:
    os.chown(temporary, 0, 65534)
os.replace(temporary, state)
print(f"monitor signals ok: {len(records)}")
PY
    ;;
  publish)
    python3 - <<'PY'
import json
import os
from pathlib import Path

root = Path(os.environ["ORION_MONITOR_ROOT"])
root.mkdir(parents=True, exist_ok=True)
if os.geteuid() == 0:
    for directory in (root, root.parent):
        os.chown(directory, 0, 65534)
        os.chmod(directory, 0o750)
records = []
for line in (root / "monitor-signals.jsonl").read_text(encoding="utf-8").splitlines():
    record = json.loads(line)
    fields = {"type", "service", "status", "recorded_at", "dependency_kind"}
    if not isinstance(record, dict) or not {"type", "service", "status", "recorded_at"} <= set(record) or set(record) - fields:
        raise SystemExit("monitor record contains an unapproved field")
    if record["type"] not in {"probe", "container_exit", "container_restart", "shutdown_deadline", "dependency"}:
        raise SystemExit("monitor record type is not approved")
    if record["service"] not in {"postgres", "rustfs", "storage-init", "server", "proxy", "blackbox"}:
        raise SystemExit("monitor record service is not approved")
    if record["status"] not in {"ok", "stopped", "degraded", "deadline", "available", "unavailable"}:
        raise SystemExit("monitor record status is not approved")
    if type(record["recorded_at"]) is not int or record["recorded_at"] <= 0:
        raise SystemExit("monitor record timestamp is invalid")
    kind = record.get("dependency_kind", "none")
    if kind not in {"readiness", "database", "object_store", "none"}:
        raise SystemExit("monitor dependency kind is not approved")
    record["dependency_kind"] = kind
    records.append(record)
if not 1 <= len(records) <= 64:
    raise SystemExit("monitor snapshot must contain 1..64 records")
counts = {}
for record in records:
    key = (record["type"], record["service"], record["dependency_kind"])
    counts[key] = counts.get(key, 0) + 1
lines = [
    "# HELP orion_monitor_signals_total Bounded monitor signal count",
    "# TYPE orion_monitor_signals_total counter",
]
for (event_type, service, kind), count in sorted(counts.items()):
    lines.append(
        f'orion_monitor_signals_total{{type="{event_type}",service="{service}",dependency_kind="{kind}"}} {count}'
    )
lines.append("orion_monitor_snapshot_valid 1")
content = "\n".join(lines) + "\n"
temporary = root / ".orion-monitor.prom.tmp"
final = root / "orion-monitor.prom"
try:
    with open(temporary, "w", encoding="utf-8") as output:
        output.write(content)
    os.chmod(temporary, 0o640)
    if os.geteuid() == 0:
        os.chown(temporary, 0, 65534)
    os.replace(temporary, final)
finally:
    temporary.unlink(missing_ok=True)
print("monitor publish ok")
PY
    ;;
  run)
    exec python3 -u - <<'PY'
import json
import os
from pathlib import Path
import selectors
import subprocess
import time

root = Path(os.environ["ORION_MONITOR_ROOT"])
root.mkdir(parents=True, exist_ok=True)
if os.geteuid() == 0:
    for directory in (root, root.parent):
        os.chown(directory, 0, 65534)
        os.chmod(directory, 0o750)
names = {
    "orion2-postgres-1": "postgres",
    "orion2-rustfs-1": "rustfs",
    "orion2-storage-init-1": "storage-init",
    "orion2-server-1": "server",
    "orion2-proxy-1": "proxy",
    "orion2-blackbox-1": "blackbox",
}
container_names = {service: name for name, service in names.items()}
state = root / "monitor-signals.jsonl"
records = []
seen = set()
stop_started = {}
last_dependency = None
last_probe = 0.0
interval = max(1.0, min(30.0, float(os.environ.get("ORION_MONITOR_INTERVAL_SECONDS", "5"))))
shutdown_timeout = max(1, min(30, int(os.environ.get("ORION_SHUTDOWN_TIMEOUT_SECONDS", "30"))))


def validate_records(items):
    fields = {"type", "service", "status", "recorded_at", "dependency_kind"}
    if not isinstance(items, list) or not 1 <= len(items) <= 64:
        raise ValueError("invalid monitor snapshot size")
    validated = []
    for record in items:
        if not isinstance(record, dict) or not {"type", "service", "status", "recorded_at"} <= set(record) or set(record) - fields:
            raise ValueError("unapproved monitor record field")
        if record["type"] not in {"probe", "container_exit", "container_restart", "shutdown_deadline", "dependency"}:
            raise ValueError("unapproved monitor record type")
        if record["service"] not in container_names:
            raise ValueError("unapproved monitor service")
        if record["status"] not in {"ok", "stopped", "degraded", "deadline", "available", "unavailable"}:
            raise ValueError("unapproved monitor status")
        if type(record["recorded_at"]) is not int or record["recorded_at"] <= 0:
            raise ValueError("invalid monitor timestamp")
        kind = record.get("dependency_kind", "none")
        if kind not in {"readiness", "database", "object_store", "none"}:
            raise ValueError("unapproved dependency kind")
        validated.append({**record, "dependency_kind": kind})
    return validated


def publish_snapshot():
    counts = {}
    for record in validate_records(records):
        key = (record["type"], record["service"], record["dependency_kind"])
        counts[key] = counts.get(key, 0) + 1
    lines = [
        "# HELP orion_monitor_signals_total Bounded monitor signal count",
        "# TYPE orion_monitor_signals_total counter",
    ]
    for (event_type, service, kind), count in sorted(counts.items()):
        lines.append(
            f'orion_monitor_signals_total{{type="{event_type}",service="{service}",dependency_kind="{kind}"}} {count}'
        )
    lines.append("orion_monitor_snapshot_valid 1")
    temporary = root / ".orion-monitor.prom.tmp"
    final = root / "orion-monitor.prom"
    try:
        with open(temporary, "w", encoding="utf-8") as output:
            output.write("\n".join(lines) + "\n")
        os.chmod(temporary, 0o640)
        if os.geteuid() == 0:
            os.chown(temporary, 0, 65534)
        os.replace(temporary, final)
    finally:
        temporary.unlink(missing_ok=True)


def write(event_type, service, status, dependency_kind=None):
    record = {
        "type": event_type,
        "service": service,
        "status": status,
        "recorded_at": int(time.time()),
    }
    if dependency_kind is not None:
        record["dependency_kind"] = dependency_kind
    records.append(record)
    del records[:-64]
    temporary = root / "monitor-signals.tmp"
    with open(temporary, "w", encoding="utf-8") as output:
        for item in records:
            output.write(json.dumps(item, sort_keys=True, separators=(",", ":")) + "\n")
    os.chmod(temporary, 0o640)
    if os.geteuid() == 0:
        os.chown(temporary, 0, 65534)
    os.replace(temporary, state)
    publish_snapshot()


def running(service):
    result = subprocess.run(
        ["docker", "inspect", "--format", "{{.State.Running}}", container_names[service]],
        capture_output=True,
        text=True,
        check=False,
        timeout=5,
    )
    return result.returncode == 0 and result.stdout.strip() == "true"


while True:
    process = subprocess.Popen(
        ["docker", "events", "--format", "{{json .}}", "--filter", "type=container"],
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
    )
    selector = selectors.DefaultSelector()
    selector.register(process.stdout, selectors.EVENT_READ)
    try:
        while process.poll() is None:
            for key, _ in selector.select(timeout=1):
                line = key.fileobj.readline()
                if not line:
                    continue
                event = json.loads(line)
                actor = event.get("Actor", {})
                service = names.get(actor.get("Attributes", {}).get("name"))
                if service is None:
                    continue
                action = event.get("Action")
                if action == "die":
                    stop_started.pop(service, None)
                    write("container_exit", service, "stopped")
                elif action in ("stop", "kill"):
                    stop_started[service] = time.time()
                elif action == "start":
                    write("container_restart" if service in seen else "probe", service, "ok")
                    seen.add(service)
                    stop_started.pop(service, None)
                elif action == "restart":
                    write("container_restart", service, "ok")
                    seen.add(service)
                    stop_started.pop(service, None)
            now = time.time()
            for service, started in list(stop_started.items()):
                if now - started >= shutdown_timeout and running(service):
                    write("shutdown_deadline", service, "deadline")
                    stop_started.pop(service, None)
            if now - last_probe >= interval:
                result = subprocess.run(
                    ["docker", "exec", "orion2-server-1", "orion-server", "health-check", "--ready"],
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    check=False,
                    timeout=5,
                )
                dependency = "available" if result.returncode == 0 else "unavailable"
                if dependency != last_dependency:
                    write("dependency", "server", dependency, "readiness")
                    last_dependency = dependency
                last_probe = now
    finally:
        selector.close()
        if process.poll() is None:
            process.kill()
        process.wait()
    time.sleep(1)
PY
    ;;
  check-listeners)
    python3 - <<'PY'
import ipaddress
import re
import subprocess

names = (
    "orion2-postgres-1",
    "orion2-rustfs-1",
    "orion2-storage-init-1",
    "orion2-server-1",
    "orion2-proxy-1",
    "orion2-blackbox-1",
)
allowed = set()


def descendants(pid):
    result = subprocess.run(["pgrep", "-P", str(pid)], capture_output=True, text=True, check=False)
    for child in result.stdout.split():
        number = int(child)
        allowed.add(number)
        descendants(number)


for name in names:
    result = subprocess.run(
        ["docker", "inspect", "--format", "{{.State.Pid}}", name],
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        continue
    pid = int(result.stdout.strip())
    if pid > 0:
        allowed.add(pid)
        descendants(pid)

result = subprocess.run(["ss", "-H", "-ltnp"], capture_output=True, text=True, check=True)
for line in result.stdout.splitlines():
    pids = {int(value) for value in re.findall(r"pid=(\d+)", line)}
    if not pids.intersection(allowed):
        continue
    fields = line.split()
    address = fields[3].rsplit(":", 1)[0].strip("[]")
    try:
        loopback = ipaddress.ip_address(address).is_loopback
    except ValueError:
        loopback = False
    if not loopback:
        raise SystemExit("stack listener is not loopback")
print("monitor listeners ok")
PY
    ;;
  *)
    printf 'usage: monitor.sh run|signals|publish|check-listeners\n' >&2
    exit 2
    ;;
esac
