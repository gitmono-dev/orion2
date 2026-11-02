#!/usr/bin/env bash
set -euo pipefail
umask 077

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
MODE="${1:-}"
[[ "${MODE}" == "definitions" || "${MODE}" == "trigger" || "${MODE}" == "recover" || "${MODE}" == "notify" ]] || { printf 'usage: alert-smoke.sh definitions|trigger|recover|notify\n' >&2; exit 2; }
[[ "${RUN_ID:-}" =~ ^[a-z0-9][a-z0-9-]{0,48}$ ]] || { printf 'RUN_ID is required and must be valid\n' >&2; exit 1; }
WORK="${ROOT}/.tmp/test-infra/${RUN_ID}/alert-${MODE}"
[[ ! -e "${WORK}" ]] || { printf 'alert work directory already exists\n' >&2; exit 1; }
mkdir -p "${WORK}"
NOTIFY_PID=""
cleanup() {
  local result=$?
  trap - EXIT
  set +e
  if [[ -n "${NOTIFY_PID}" ]]; then
    kill "${NOTIFY_PID}" >/dev/null 2>&1
    wait "${NOTIFY_PID}" >/dev/null 2>&1
  fi
  if [[ "${MODE}" == "notify" ]]; then
    docker rm -f orion2-alertmanager-1 orion2-prometheus-1 orion2-node-exporter-1 >/dev/null 2>&1
    docker volume rm "orion2-alert-notify-prom-${RUN_ID}" "orion2-alert-notify-am-${RUN_ID}" >/dev/null 2>&1
    if [[ -d "${WORK}/metrics" ]]; then
      chmod 0777 "${WORK}"
      docker run --rm --user 0 --volume "${WORK}:${WORK}" \
        --entrypoint /bin/sh "${AUDIT_IMAGE}" -c 'chmod 0777 "$1/metrics"; rm -rf -- "$1/metrics"' _ "${WORK}" >/dev/null 2>&1
      chmod 0711 "${WORK}"
    fi
    docker image rm "${AUDIT_IMAGE}" >/dev/null 2>&1
  fi
  rm -rf -- "${WORK}"
  exit "${result}"
}
trap cleanup EXIT
PROMETHEUS_IMAGE="prom/prometheus:v3.7.3@sha256:49214755b6153f90a597adcbff0252cc61069f8ab69ce8411285cd4a560e8038"
ALERTMANAGER_IMAGE="prom/alertmanager:v0.28.1@sha256:27c475db5fb156cab31d5c18a4251ac7ed567746a2483ff264516437a39b15ba"
AUDIT_IMAGE="orion2-alert-audit-${RUN_ID}"

python3 - "${ROOT}" "${WORK}" <<'PY'
from pathlib import Path
import sys
import yaml

root, work = map(Path, sys.argv[1:])
document = yaml.safe_load((root / "deploy/alerts.yaml").read_text(encoding="utf-8"))
rules = [rule for group in document["groups"] for rule in group["rules"]]
expected = {
    "Orion Database Outage", "Orion S3 Outage", "Orion Startup Failure",
    "Orion Restart Exhaustion", "Orion Readiness Failure", "Orion Shutdown Deadline",
}
assert len(rules) == 6 and {rule["alert"] for rule in rules} == expected
by_name = {rule["alert"]: rule for rule in rules}
cases = [
    ("Orion Database Outage", "dependency", "db", "unavailable", "0 1 1 1"),
    ("Orion S3 Outage", "dependency", "s3", "unavailable", "0 1 1 1"),
    ("Orion Startup Failure", "container_exit", "none", "stopped", "0 1 1 1"),
    ("Orion Restart Exhaustion", "container_restart", "none", "ok", "0 3 3 3"),
    ("Orion Readiness Failure", "probe_success", "none", "0", "1 0 0 0"),
    ("Orion Shutdown Deadline", "shutdown_deadline", "none", "deadline", "0 1 1 1"),
]
series = []
checks = []
for name, event_type, kind, status, values in cases:
    if event_type == "probe_success":
        series.append({"series": "probe_success", "values": values})
        labels = {"severity": "critical"}
    else:
        series.append({
            "series": f'orion_monitor_signals_total{{type="{event_type}",service="server",status="{status}",dependency_kind="{kind}"}}',
            "values": values,
        })
        labels = {
            "dependency_kind": kind,
            "service": "server",
            "severity": "critical",
            "status": status,
            "type": event_type,
        }
    checks.append({
        "eval_time": "2m",
        "alertname": name,
        "exp_alerts": [{"exp_labels": labels, "exp_annotations": by_name[name]["annotations"]}],
    })
fixture = {
    "rule_files": ["/etc/prometheus/alerts.yaml"],
    "evaluation_interval": "1m",
    "tests": [{"interval": "1m", "input_series": series, "alert_rule_test": checks}],
}
(work / "definitions.yaml").write_text(yaml.safe_dump(fixture, sort_keys=False), encoding="utf-8")
print(f"alert definitions fixture: {len(rules)} rules")
PY

VOLUMES=(
  --volume "${ROOT}/deploy/prometheus.yaml:/etc/prometheus/prometheus.yml:ro"
  --volume "${ROOT}/deploy/alerts.yaml:/etc/prometheus/alerts.yaml:ro"
  --volume "${WORK}:${WORK}:ro"
)
if [[ "${MODE}" == "notify" ]]; then
  python3 - "${ROOT}" "${WORK}" <<'PY'
from pathlib import Path
import sys
import yaml

root, work = map(Path, sys.argv[1:])
config = yaml.safe_load((root / "deploy/prometheus.yaml").read_text(encoding="utf-8"))
config["scrape_configs"] = [job for job in config["scrape_configs"] if job["job_name"] == "node-exporter"]
metrics = work / "metrics"
metrics.mkdir()
(work / "prometheus.yml").write_text(yaml.safe_dump(config, sort_keys=False), encoding="utf-8")
(metrics / "orion-monitor.prom").write_text("probe_success 0\n", encoding="utf-8")
PY
  python3 - "${WORK}" <<'PY' &
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import json
import sys

work = Path(sys.argv[1])


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        if not 0 < length <= 65536:
            self.send_error(400)
            return
        try:
            document = json.loads(self.rfile.read(length))
        except (UnicodeDecodeError, json.JSONDecodeError):
            self.send_error(400)
            return
        with (work / "notifications.jsonl").open("a", encoding="utf-8") as output:
            output.write(json.dumps(document, sort_keys=True, separators=(",", ":")) + "\n")
        self.send_response(204)
        self.end_headers()

    def log_message(self, *args):
        pass


server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
(work / "receiver.port").write_text(str(server.server_port), encoding="utf-8")
server.serve_forever()
PY
  NOTIFY_PID=$!
  for _ in $(seq 1 50); do
    [[ -s "${WORK}/receiver.port" ]] && break
    sleep 0.1
  done
  [[ -s "${WORK}/receiver.port" ]] || { printf 'notification receiver did not start\n' >&2; exit 1; }
  printf 'http://127.0.0.1:%s/notify' "$(cat "${WORK}/receiver.port")" > "${WORK}/webhook-url"
  chmod 0711 "${WORK}"
  docker run --rm --user 0 --volume "${WORK}:${WORK}" \
    --entrypoint /bin/sh "${ALERTMANAGER_IMAGE}" -c \
    'chown 0:65534 "$1" "$2" "$3" "$4"; chmod 0750 "$4"; chmod 0640 "$1" "$2" "$3"' \
    _ "${WORK}/webhook-url" "${WORK}/metrics/orion-monitor.prom" "${WORK}/prometheus.yml" "${WORK}/metrics"
  for name in orion2-alertmanager-1 orion2-prometheus-1 orion2-node-exporter-1; do
    [[ -z "$(docker ps -aq --filter "name=^/${name}$")" ]] || { printf '%s is already in use\n' "${name}" >&2; exit 1; }
  done
  timeout 30 docker run --detach --name orion2-node-exporter-1 --network host \
    --user 65534:65534 --label "orion2.test.run_id=${RUN_ID}" \
    --volume "${WORK}/metrics:/var/lib/orion2/monitor:ro" \
    prom/node-exporter:v1.10.2@sha256:3ac34ce007accad95afed72149e0d2b927b7e42fd1c866149b945b84737c62c3 \
    --collector.disable-defaults --collector.textfile \
    --collector.textfile.directory=/var/lib/orion2/monitor \
    --web.listen-address=127.0.0.1:9100 >/dev/null
  timeout 30 docker run --detach --name orion2-prometheus-1 --network host \
    --user 65534:65534 --label "orion2.test.run_id=${RUN_ID}" \
    --volume "${WORK}/prometheus.yml:/etc/prometheus/prometheus.yml:ro" \
    --volume "${ROOT}/deploy/alerts.yaml:/etc/prometheus/alerts.yaml:ro" \
    --volume "orion2-alert-notify-prom-${RUN_ID}:/prometheus" \
    "${PROMETHEUS_IMAGE}" \
    --config.file=/etc/prometheus/prometheus.yml \
    --storage.tsdb.path=/prometheus \
    --storage.tsdb.retention.time=7d \
    --storage.tsdb.retention.size=1GiB \
    --web.listen-address=127.0.0.1:9090 >/dev/null
  ALERTMANAGER_RENDERER="$(python3 - "${ROOT}" <<'PY'
from pathlib import Path
import sys
import yaml

compose = yaml.safe_load((Path(sys.argv[1]) / "deploy/compose.yaml").read_text(encoding="utf-8"))
print(compose["services"]["alertmanager"]["command"][0], end="")
PY
)"
  timeout 30 docker run --detach --name orion2-alertmanager-1 --network host \
    --user 65534:65534 --label "orion2.test.run_id=${RUN_ID}" \
    --env ORION_ALERT_WEBHOOK_URL_FILE=/run/secrets/webhook-url \
    --volume "${WORK}/webhook-url:/run/secrets/webhook-url:ro" \
    --volume "${ROOT}/deploy/alertmanager.yaml:/etc/alertmanager/alertmanager.template.yml:ro" \
    --volume "orion2-alert-notify-am-${RUN_ID}:/alertmanager" \
    --entrypoint /bin/sh "${ALERTMANAGER_IMAGE}" -ec "${ALERTMANAGER_RENDERER}" >/dev/null
  [[ "$(docker inspect --format '{{.Config.User}}' orion2-alertmanager-1)" == "65534:65534" ]]
  wait_notification() {
    local expected="$1"
    python3 - "${WORK}" "${expected}" <<'PY'
from pathlib import Path
import json
import sys
import time

work, expected = Path(sys.argv[1]), sys.argv[2]
for _ in range(120):
    documents = []
    path = work / "notifications.jsonl"
    if path.exists():
        documents = [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()]
    for document in documents:
        for alert in document.get("alerts", []):
            if alert.get("status") == expected and alert.get("labels", {}).get("alertname") == "Orion Readiness Failure":
                assert set(alert["labels"]) == {"alertname", "severity", "job", "instance"}
                assert alert["labels"]["job"] == "node-exporter"
                assert alert["labels"]["instance"] == "127.0.0.1:9100"
                assert set(alert.get("annotations", {})) <= {"summary", "recovery"}
                print(f"alert notify {expected} ok")
                raise SystemExit(0)
    time.sleep(1)
raise SystemExit(f"notification was not delivered: {expected}")
PY
  }
  wait_notification firing
  docker build --quiet --tag "${AUDIT_IMAGE}" - <<'EOF'
FROM debian:trixie-slim@sha256:f6b08b09a05725f9431502d3b5714f5c4576e82c1a84fa1debe0c24a7e0c3ec4
RUN apt-get update && apt-get install -y --no-install-recommends python3 procps iproute2 && rm -rf /var/lib/apt/lists/*
EOF
  docker run --rm -i --user 0 --volume "${WORK}:${WORK}" \
    --entrypoint python3 "${AUDIT_IMAGE}" - "${WORK}" <<'PY'
import os
from pathlib import Path
import sys

work = Path(sys.argv[1])
temporary = work / "metrics" / ".orion-monitor.tmp"
with temporary.open("w", encoding="utf-8") as output:
    output.write("probe_success 1\n")
os.chmod(temporary, 0o640)
os.chown(temporary, 0, 65534)
os.replace(temporary, work / "metrics" / "orion-monitor.prom")
PY
  wait_notification resolved
  docker run --rm -i --pid container:orion2-alertmanager-1 \
    --network container:orion2-alertmanager-1 --user 0 --cap-add SYS_PTRACE \
    --entrypoint python3 "${AUDIT_IMAGE}" - <<'PY'
import re
import subprocess

allowed = {1}


def descendants(pid):
    result = subprocess.run(["pgrep", "-P", str(pid)], capture_output=True, text=True, check=False, timeout=5)
    for child in result.stdout.split():
        number = int(child)
        allowed.add(number)
        descendants(number)


for pid in list(allowed):
    descendants(pid)
listeners = set()
result = subprocess.run(["ss", "-H", "-ltnp"], capture_output=True, text=True, check=True, timeout=5)
for line in result.stdout.splitlines():
    pids = {int(value) for value in re.findall(r"pid=(\d+)", line)}
    if pids.intersection(allowed):
        listeners.add(line.split()[3])
assert listeners == {"127.0.0.1:9093"}, (listeners, allowed)
print("alertmanager listener ok")
PY
  [[ ! -e "${WORK}/metrics/.orion-monitor.tmp" ]]
  exit 0
fi
if [[ "${MODE}" == "trigger" ]]; then
  python3 - "${ROOT}" "${WORK}" <<'PY'
from pathlib import Path
import sys
import yaml

root, work = map(Path, sys.argv[1:])
document = yaml.safe_load((root / "deploy/alerts.yaml").read_text(encoding="utf-8"))
by_name = {rule["alert"]: rule for group in document["groups"] for rule in group["rules"]}
scenarios = {
    "database": [("Orion Database Outage", "dependency", "db", "unavailable", "0 1 1 1")],
    "s3": [("Orion S3 Outage", "dependency", "s3", "unavailable", "0 1 1 1")],
    "startup": [
        ("Orion Startup Failure", "container_exit", "none", "stopped", "0 1 1 1"),
        ("Orion Restart Exhaustion", "container_restart", "none", "ok", "0 3 3 3"),
    ],
    "readiness": [("Orion Readiness Failure", "probe_success", "none", "0", "1 0 0 0")],
    "shutdown": [("Orion Shutdown Deadline", "shutdown_deadline", "none", "deadline", "0 1 1 1")],
}
for scenario, cases in scenarios.items():
    series = []
    checks = []
    for name, event_type, kind, status, values in cases:
        if event_type == "probe_success":
            series.append({"series": "probe_success", "values": values})
            labels = {"severity": "critical"}
        else:
            series.append({
                "series": f'orion_monitor_signals_total{{type="{event_type}",service="server",status="{status}",dependency_kind="{kind}"}}',
                "values": values,
            })
            labels = {
                "dependency_kind": kind,
                "service": "server",
                "severity": "critical",
                "status": status,
                "type": event_type,
            }
        checks.append({
            "eval_time": "2m",
            "alertname": name,
            "exp_alerts": [{"exp_labels": labels, "exp_annotations": by_name[name]["annotations"]}],
        })
    fixture = {
        "rule_files": ["/etc/prometheus/alerts.yaml"],
        "evaluation_interval": "1m",
        "tests": [{"interval": "1m", "input_series": series, "alert_rule_test": checks}],
    }
    (work / f"trigger-{scenario}.yaml").write_text(yaml.safe_dump(fixture, sort_keys=False), encoding="utf-8")
print(f"alert trigger fixtures: {len(scenarios)}")
PY
  for scenario in database s3 startup readiness shutdown; do
    timeout 60 docker run --rm --user 0 "${VOLUMES[@]}" \
      --entrypoint /bin/promtool "${PROMETHEUS_IMAGE}" test rules "${WORK}/trigger-${scenario}.yaml"
    printf 'alert trigger ok: %s\n' "${scenario}"
  done
  exit 0
fi
if [[ "${MODE}" == "recover" ]]; then
  python3 - "${ROOT}" "${WORK}" <<'PY'
from pathlib import Path
import sys
import yaml

root, work = map(Path, sys.argv[1:])
scenarios = {
    "database": ([("Orion Database Outage", "dependency", "db", "unavailable", "0 1 1 1 1 1 1 1 1")], "8m"),
    "s3": ([("Orion S3 Outage", "dependency", "s3", "unavailable", "0 1 1 1 1 1 1 1 1")], "8m"),
    "startup": (
        [
            ("Orion Startup Failure", "container_exit", "none", "stopped", "0 1 1 1 1 1 1 1 1"),
            ("Orion Restart Exhaustion", "container_restart", "none", "ok", "0 " + " ".join(["3"] * 17)),
        ],
        "17m",
    ),
    "readiness": ([("Orion Readiness Failure", "probe_success", "none", "0", "1 0 0 1 1 1 1")], "6m"),
    "shutdown": ([("Orion Shutdown Deadline", "shutdown_deadline", "none", "deadline", "0 1 1 1 1 1 1 1 1")], "8m"),
}
for scenario, (cases, recovery_time) in scenarios.items():
    series = []
    checks = []
    for name, event_type, kind, status, values in cases:
        if event_type == "probe_success":
            series.append({"series": "probe_success", "values": values})
        else:
            series.append({
                "series": f'orion_monitor_signals_total{{type="{event_type}",service="server",status="{status}",dependency_kind="{kind}"}}',
                "values": values,
            })
        checks.append({"eval_time": recovery_time, "alertname": name, "exp_alerts": []})
    fixture = {
        "rule_files": ["/etc/prometheus/alerts.yaml"],
        "evaluation_interval": "1m",
        "tests": [{"interval": "1m", "input_series": series, "alert_rule_test": checks}],
    }
    (work / f"recover-{scenario}.yaml").write_text(yaml.safe_dump(fixture, sort_keys=False), encoding="utf-8")
print(f"alert recovery fixtures: {len(scenarios)}")
PY
  for scenario in database s3 startup readiness shutdown; do
    timeout 60 docker run --rm --user 0 "${VOLUMES[@]}" \
      --entrypoint /bin/promtool "${PROMETHEUS_IMAGE}" test rules "${WORK}/recover-${scenario}.yaml"
    printf 'alert recover ok: %s\n' "${scenario}"
  done
  exit 0
fi
timeout 30 docker run --rm --user 0 "${VOLUMES[@]}" \
  --entrypoint /bin/promtool "${PROMETHEUS_IMAGE}" check config /etc/prometheus/prometheus.yml
timeout 30 docker run --rm --user 0 "${VOLUMES[@]}" \
  --entrypoint /bin/promtool "${PROMETHEUS_IMAGE}" check rules /etc/prometheus/alerts.yaml
timeout 60 docker run --rm --user 0 "${VOLUMES[@]}" \
  --entrypoint /bin/promtool "${PROMETHEUS_IMAGE}" test rules "${WORK}/definitions.yaml"
printf 'alert definitions smoke ok\n'
