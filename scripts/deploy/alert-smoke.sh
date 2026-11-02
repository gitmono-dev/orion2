#!/usr/bin/env bash
set -euo pipefail
umask 077

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
MODE="${1:-}"
[[ "${MODE}" == "definitions" || "${MODE}" == "trigger" || "${MODE}" == "recover" ]] || { printf 'usage: alert-smoke.sh definitions|trigger|recover\n' >&2; exit 2; }
[[ "${RUN_ID:-}" =~ ^[a-z0-9][a-z0-9-]{0,48}$ ]] || { printf 'RUN_ID is required and must be valid\n' >&2; exit 1; }
WORK="${ROOT}/.tmp/test-infra/${RUN_ID}/alert-${MODE}"
[[ ! -e "${WORK}" ]] || { printf 'alert work directory already exists\n' >&2; exit 1; }
mkdir -p "${WORK}"
trap 'rm -rf -- "${WORK}"' EXIT
PROMETHEUS_IMAGE="prom/prometheus:v3.7.3@sha256:49214755b6153f90a597adcbff0252cc61069f8ab69ce8411285cd4a560e8038"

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
