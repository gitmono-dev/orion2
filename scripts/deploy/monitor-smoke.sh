#!/usr/bin/env bash
set -euo pipefail
umask 077

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
MODE="${1:-}"
[[ "${MODE}" == "signals" || "${MODE}" == "textfile" || "${MODE}" == "publish" || "${MODE}" == "node" || "${MODE}" == "stack" ]] || { printf 'usage: monitor-smoke.sh signals|textfile|publish|node|stack\n' >&2; exit 2; }
[[ "${RUN_ID:-}" =~ ^[a-z0-9][a-z0-9-]{0,48}$ ]] || { printf 'RUN_ID is required and must be valid\n' >&2; exit 1; }
source "${ROOT}/scripts/test-infra/common.sh"
load_manifest
MANIFEST_DIR="${ROOT}/.tmp/test-infra/${RUN_ID}"
WORK="${MANIFEST_DIR}/monitor-signals"
[[ ! -e "${WORK}" ]] || { printf 'monitor work directory already exists\n' >&2; exit 1; }
mkdir -p "${WORK}/secrets" "${WORK}/ops/current"
SERVER_IMAGE="orion2-monitor-${RUN_ID}"
SERVER_STARTED=0
BLACKBOX_STARTED=0
NODE_STARTED=0
PROMETHEUS_STARTED=0
PROMETHEUS_VOLUME="orion2-prometheus-${RUN_ID}"
MONITOR_PID=""
OUTSIDE_PID=""

cleanup() {
  local result=$?
  trap - EXIT
  set +e
  if [[ -n "${MONITOR_PID}" ]]; then
    kill "${MONITOR_PID}" >/dev/null 2>&1
    wait "${MONITOR_PID}" >/dev/null 2>&1
  fi
  if [[ -n "${OUTSIDE_PID}" ]]; then
    kill "${OUTSIDE_PID}" >/dev/null 2>&1
    wait "${OUTSIDE_PID}" >/dev/null 2>&1
  fi
  if (( SERVER_STARTED == 1 )); then
    docker rm -f orion2-server-1 >/dev/null 2>&1
  fi
  if (( BLACKBOX_STARTED == 1 )); then
    docker rm -f orion2-blackbox-1 >/dev/null 2>&1
  fi
  if (( NODE_STARTED == 1 )); then
    docker rm -f orion2-node-exporter-1 >/dev/null 2>&1
  fi
  if (( PROMETHEUS_STARTED == 1 )); then
    docker rm -f orion2-prometheus-1 >/dev/null 2>&1
  fi
  if [[ "${MODE}" == "stack" ]]; then
    docker volume rm "${PROMETHEUS_VOLUME}" >/dev/null 2>&1
  fi
  if [[ "${MODE}" != "signals" && -d "${WORK}/ops" ]]; then
    timeout 30 docker run --rm --user 0 \
      --volume "${WORK}:${WORK}" \
      --entrypoint /bin/bash "${SERVER_IMAGE}" \
      -c 'rm -rf -- "$1"' _ "${WORK}/ops" >/dev/null 2>&1
  fi
  docker image rm "${SERVER_IMAGE}" >/dev/null 2>&1
  if [[ -n "${STORAGE_CONTAINER:-}" ]]; then
    timeout 30 docker exec --user 0 "${STORAGE_CONTAINER}" /bin/sh -c \
      'rm -f /tmp/monitor-admin-id /tmp/monitor-admin-secret /tmp/monitor-server-id /tmp/monitor-server-secret /tmp/monitor-bootstrap.sh' >/dev/null 2>&1
  fi
  if [[ -d "${WORK}" ]]; then
    rm -rf -- "${WORK}"
  fi
  exit "${result}"
}
trap cleanup EXIT

printf '%s\n' "ORION_OPS_ROOT=${WORK}/ops" > "${WORK}/ops.env"
python3 - "${WORK}/fixture.json" <<'PY'
import json
import sys

events = [
    {"type": "probe", "service": "server", "status": "ok"},
    {"type": "container_exit", "service": "server", "status": "stopped"},
    {"type": "container_restart", "service": "server", "status": "ok"},
    {"type": "shutdown_deadline", "service": "server", "status": "deadline"},
    {"type": "dependency", "service": "server", "status": "available", "dependency_kind": "readiness"},
]
with open(sys.argv[1], "w", encoding="utf-8") as output:
    json.dump(events, output)
PY
ORION_MONITOR_OPS_ENV="${WORK}/ops.env" ORION_MONITOR_FIXTURE="${WORK}/fixture.json" \
  "${ROOT}/scripts/deploy/monitor.sh" signals
python3 - "${WORK}" <<'PY'
import json
from pathlib import Path
import sys

root = Path(sys.argv[1])
lines = (root / "ops/current/monitor-signals.jsonl").read_text(encoding="utf-8").splitlines()
events = [json.loads(line) for line in lines]
assert len(events) == 5
assert {event["type"] for event in events} == {"probe", "container_exit", "container_restart", "shutdown_deadline", "dependency"}
assert all(set(event) <= {"type", "service", "status", "recorded_at", "dependency_kind"} for event in events)
assert not list(root.rglob("*.prom"))
PY

python3 - "${WORK}" "${POSTGRES_PORT}" "${ORION_TEST_PG_DB}" <<'PY'
import os
from pathlib import Path
import secrets
import sys

work = Path(sys.argv[1])
pg_port, database = sys.argv[2:]
password = secrets.token_hex(24)
values = {
    "database-url": f"postgresql://orion2_monitor:{password}@127.0.0.1:{pg_port}/{database}",
    "jwt-hmac": secrets.token_hex(48),
    "s3-access": f"orion2-monitor-{os.environ['RUN_ID']}",
    "s3-secret": secrets.token_hex(32),
}
for name, value in values.items():
    path = work / "secrets" / name
    path.write_text(value, encoding="utf-8")
    path.chmod(0o600)
sql = (
    f"CREATE ROLE orion2_monitor LOGIN PASSWORD '{password}';\n"
    f'GRANT CONNECT ON DATABASE "{database}" TO orion2_monitor;\n'
    "GRANT USAGE, CREATE ON SCHEMA public TO orion2_monitor;\n"
)
path = work / "create-role.sql"
path.write_text(sql, encoding="utf-8")
path.chmod(0o600)
PY
timeout 30 docker exec -i "orion2-${RUN_ID}-postgres-1" \
  psql -U orion2 -d "${ORION_TEST_PG_DB}" -v ON_ERROR_STOP=1 \
  < "${WORK}/create-role.sql" >/dev/null
STORAGE_CONTAINER="orion2-${RUN_ID}-rustfs-init-1"
timeout 30 docker exec "${STORAGE_CONTAINER}" /bin/sh -c \
  'umask 077; printf "%s" "${ORION_TEST_S3_ACCESS_KEY_ID}" > /tmp/monitor-admin-id; printf "%s" "${ORION_TEST_S3_SECRET_ACCESS_KEY}" > /tmp/monitor-admin-secret'
chmod 0644 "${WORK}/secrets/s3-access" "${WORK}/secrets/s3-secret"
timeout 30 docker cp "${WORK}/secrets/s3-access" "${STORAGE_CONTAINER}:/tmp/monitor-server-id" >/dev/null
timeout 30 docker cp "${WORK}/secrets/s3-secret" "${STORAGE_CONTAINER}:/tmp/monitor-server-secret" >/dev/null
timeout 30 docker cp "${ROOT}/scripts/deploy/bootstrap-storage.sh" "${STORAGE_CONTAINER}:/tmp/monitor-bootstrap.sh" >/dev/null
timeout 180 docker exec \
  -e ORION_STORAGE_ADMIN_ACCESS_KEY_FILE=/tmp/monitor-admin-id \
  -e ORION_STORAGE_ADMIN_SECRET_KEY_FILE=/tmp/monitor-admin-secret \
  -e ORION_STORAGE_SERVER_ACCESS_KEY_FILE=/tmp/monitor-server-id \
  -e ORION_STORAGE_SERVER_SECRET_KEY_FILE=/tmp/monitor-server-secret \
  -e ORION_STORAGE_BUCKET="${ORION_TEST_S3_BUCKET}" \
  -e ORION_STORAGE_POLICY_NAME="orion2-${RUN_ID}-server" \
  -e ORION_STORAGE_ENDPOINT=http://rustfs:9000 \
  "${STORAGE_CONTAINER}" /bin/sh /tmp/monitor-bootstrap.sh
timeout 30 docker exec --user 0 "${STORAGE_CONTAINER}" /bin/sh -c \
  'rm -f /tmp/monitor-admin-id /tmp/monitor-admin-secret /tmp/monitor-server-id /tmp/monitor-server-secret /tmp/monitor-bootstrap.sh'

cargo build -p orion-server
cp "${ROOT}/target/debug/orion-server" "${WORK}/orion-server"
cat > "${WORK}/Dockerfile" <<'EOF'
FROM debian:trixie-slim@sha256:f6b08b09a05725f9431502d3b5714f5c4576e82c1a84fa1debe0c24a7e0c3ec4
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates python3 procps iproute2 && rm -rf /var/lib/apt/lists/*
COPY orion-server /usr/local/bin/orion-server
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/orion-server"]
EOF
timeout 180 docker build --quiet --tag "${SERVER_IMAGE}" "${WORK}" >/dev/null
if [[ "${MODE}" == "textfile" ]]; then
  docker run --rm --user 0 \
    --volume "${WORK}:${WORK}" \
    --volume "${ROOT}/scripts/deploy/monitor.sh:/usr/local/bin/monitor.sh:ro" \
    --env ORION_MONITOR_OPS_ENV="${WORK}/ops.env" \
    --env ORION_MONITOR_FIXTURE="${WORK}/fixture.json" \
    --entrypoint /bin/bash "${SERVER_IMAGE}" /usr/local/bin/monitor.sh signals
  chmod 0711 "${WORK}"
  docker run --rm -i --user 0 \
    --volume "${WORK}:${WORK}" \
    --entrypoint python3 "${SERVER_IMAGE}" - "${WORK}" <<'PY'
from pathlib import Path
import stat
import sys

root = Path(sys.argv[1])
for directory in (root / "ops", root / "ops/current"):
    metadata = directory.stat()
    assert metadata.st_uid == 0 and metadata.st_gid == 65534
    assert stat.S_IMODE(metadata.st_mode) == 0o750
state = root / "ops/current/monitor-signals.jsonl"
metadata = state.stat()
assert metadata.st_uid == 0 and metadata.st_gid == 65534
assert stat.S_IMODE(metadata.st_mode) == 0o640
assert not list(root.rglob("*.prom"))
PY
  docker run --rm --user 65534:65534 \
    --volume "${WORK}:${WORK}:ro" \
    --entrypoint /bin/cat "${SERVER_IMAGE}" \
    "${WORK}/ops/current/monitor-signals.jsonl" >/dev/null
  printf 'monitor textfile smoke ok\n'
  exit 0
fi
if [[ "${MODE}" == "publish" ]]; then
  docker run --rm --user 0 \
    --volume "${WORK}:${WORK}" \
    --volume "${ROOT}/scripts/deploy/monitor.sh:/usr/local/bin/monitor.sh:ro" \
    --env ORION_MONITOR_OPS_ENV="${WORK}/ops.env" \
    --env ORION_MONITOR_FIXTURE="${WORK}/fixture.json" \
    --entrypoint /bin/bash "${SERVER_IMAGE}" /usr/local/bin/monitor.sh signals
  docker run --rm --user 0 \
    --volume "${WORK}:${WORK}" \
    --volume "${ROOT}/scripts/deploy/monitor.sh:/usr/local/bin/monitor.sh:ro" \
    --env ORION_MONITOR_OPS_ENV="${WORK}/ops.env" \
    --entrypoint /bin/bash "${SERVER_IMAGE}" /usr/local/bin/monitor.sh publish
  chmod 0711 "${WORK}"
  docker run --rm -i --user 0 \
    --volume "${WORK}:${WORK}" \
    --volume "${ROOT}/scripts/deploy/monitor.sh:/usr/local/bin/monitor.sh:ro" \
    --env ORION_MONITOR_OPS_ENV="${WORK}/ops.env" \
    --entrypoint python3 "${SERVER_IMAGE}" - "${WORK}" <<'PY'
import hashlib
import json
from pathlib import Path
import stat
import subprocess
import sys
import threading
import time

root = Path(sys.argv[1])
final = root / "ops/current/orion-monitor.prom"
temporary = root / "ops/current/.orion-monitor.prom.tmp"
metadata = final.stat()
assert metadata.st_uid == 0 and metadata.st_gid == 65534
assert stat.S_IMODE(metadata.st_mode) == 0o640
assert final.read_text(encoding="utf-8").endswith("orion_monitor_snapshot_valid 1\n")
assert not temporary.exists()
errors = []


def read_snapshot():
    for _ in range(100):
        try:
            content = final.read_text(encoding="utf-8")
            if not content.endswith("orion_monitor_snapshot_valid 1\n"):
                errors.append("partial snapshot")
        except Exception as error:
            errors.append(type(error).__name__)
        time.sleep(0.001)


reader = threading.Thread(target=read_snapshot)
reader.start()
for _ in range(5):
    subprocess.run(["/bin/bash", "/usr/local/bin/monitor.sh", "publish"], check=True)
reader.join()
assert not errors, errors
expected = hashlib.sha256(final.read_bytes()).hexdigest()
(root / "ops/current/monitor-signals.jsonl").write_text(
    json.dumps({
        "type": "dependency",
        "service": "server",
        "status": "available",
        "dependency_kind": "readiness",
        "recorded_at": 1,
        "payload": "forbidden",
    }) + "\n",
    encoding="utf-8",
)
result = subprocess.run(["/bin/bash", "/usr/local/bin/monitor.sh", "publish"], check=False)
assert result.returncode != 0
assert hashlib.sha256(final.read_bytes()).hexdigest() == expected
assert not temporary.exists()
assert not (root / "ops/current/monitor-signals.tmp").exists()
print("monitor publish smoke ok")
PY
  docker run --rm --user 65534:65534 \
    --volume "${WORK}:${WORK}:ro" \
    --entrypoint /bin/cat "${SERVER_IMAGE}" \
    "${WORK}/ops/current/orion-monitor.prom" >/dev/null
  exit 0
fi
if [[ "${MODE}" == "node" ]]; then
  docker run --rm --user 0 \
    --volume "${WORK}:${WORK}" \
    --volume "${ROOT}/scripts/deploy/monitor.sh:/usr/local/bin/monitor.sh:ro" \
    --env ORION_MONITOR_OPS_ENV="${WORK}/ops.env" \
    --env ORION_MONITOR_FIXTURE="${WORK}/fixture.json" \
    --entrypoint /bin/bash "${SERVER_IMAGE}" /usr/local/bin/monitor.sh signals
  docker run --rm --user 0 \
    --volume "${WORK}:${WORK}" \
    --volume "${ROOT}/scripts/deploy/monitor.sh:/usr/local/bin/monitor.sh:ro" \
    --env ORION_MONITOR_OPS_ENV="${WORK}/ops.env" \
    --entrypoint /bin/bash "${SERVER_IMAGE}" /usr/local/bin/monitor.sh publish
  chmod 0711 "${WORK}"
  [[ -z "$(docker ps -aq --filter 'name=^/orion2-node-exporter-1$')" ]] || { printf 'node-exporter container name is already in use\n' >&2; exit 1; }
  timeout 30 docker run --detach --name orion2-node-exporter-1 --network host \
    --user 65534:65534 \
    --label "orion2.test.run_id=${RUN_ID}" --label "orion2.test.owner=pt01-03" \
    --volume "${WORK}/ops/current:/var/lib/orion2/monitor:ro" \
    prom/node-exporter:v1.10.2@sha256:3ac34ce007accad95afed72149e0d2b927b7e42fd1c866149b945b84737c62c3 \
    --collector.disable-defaults --collector.textfile \
    --collector.textfile.directory=/var/lib/orion2/monitor \
    --web.listen-address=127.0.0.1:9100 >/dev/null
  NODE_STARTED=1
  docker run --rm --user 65534:65534 \
    --volume "${WORK}:${WORK}:ro" \
    --entrypoint /bin/cat "${SERVER_IMAGE}" \
    "${WORK}/ops/current/orion-monitor.prom" >/dev/null
  docker run --rm -i --pid container:orion2-node-exporter-1 \
    --network container:orion2-node-exporter-1 --user 0 --cap-add SYS_PTRACE \
    --entrypoint python3 "${SERVER_IMAGE}" - <<'PY'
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
assert listeners == {"127.0.0.1:9100"}, (listeners, allowed, result.stdout)
print("monitor node listeners ok")
PY
  python3 - "${WORK}" <<'PY'
import json
from pathlib import Path
import re
import subprocess
import sys
import time
import urllib.request

source = Path(sys.argv[1]) / "ops/current"
container = json.loads(subprocess.run(
    ["docker", "inspect", "orion2-node-exporter-1"],
    capture_output=True, text=True, check=True, timeout=5,
).stdout)[0]
assert container["Config"]["User"] == "65534:65534"
assert container["Config"]["Cmd"] == [
    "--collector.disable-defaults",
    "--collector.textfile",
    "--collector.textfile.directory=/var/lib/orion2/monitor",
    "--web.listen-address=127.0.0.1:9100",
]
mounts = [mount for mount in container["Mounts"] if mount["Destination"] == "/var/lib/orion2/monitor"]
assert len(mounts) == 1
mount = mounts[0]
assert mount["Source"] == str(source)
assert mount["RW"] is False
for _ in range(30):
    try:
        with urllib.request.urlopen("http://127.0.0.1:9100/metrics", timeout=1) as response:
            body = response.read().decode("utf-8")
        if "orion_monitor_snapshot_valid 1\n" in body:
            break
    except OSError:
        pass
    time.sleep(1)
else:
    raise SystemExit("node-exporter did not publish the complete snapshot")
collectors = set(re.findall(r'^node_scrape_collector_duration_seconds\{collector="([^"]+)"\}', body, re.MULTILINE))
assert collectors == {"textfile"}
assert "orion_monitor_signals_total{" in body
print("monitor node smoke ok")
PY
  exit 0
fi
chmod 0644 "${WORK}/secrets/database-url" "${WORK}/secrets/jwt-hmac"
[[ -z "$(docker ps -aq --filter 'name=^/orion2-server-1$')" ]] || { printf 'server container name is already in use\n' >&2; exit 1; }
[[ -z "$(docker ps -aq --filter 'name=^/orion2-blackbox-1$')" ]] || { printf 'blackbox container name is already in use\n' >&2; exit 1; }

start_server() {
  timeout 30 docker run --detach --name orion2-server-1 --network host \
    --user "$(id -u):$(id -g)" \
    --label "orion2.test.run_id=${RUN_ID}" --label "orion2.test.owner=pt01-03" \
    --env ORION_LISTEN=127.0.0.1:8080 \
    --env ORION_DATABASE_URL_FILE=/run/secrets/database-url \
    --env ORION_JWT_HMAC_SECRET_FILE=/run/secrets/jwt-hmac \
    --env ORION_JWT_ISSUER=https://orion2.internal/issuer \
    --env ORION_JWT_AUDIENCE=orion.v1.server \
    --env ORION_JWT_CURRENT_KEY_ID=orion2-current \
    --env ORION_S3_ENDPOINT="${RUSTFS_ENDPOINT}" \
    --env ORION_S3_BUCKET="${ORION_TEST_S3_BUCKET}" \
    --env ORION_S3_ACCESS_KEY_ID_FILE=/run/secrets/s3-access \
    --env ORION_S3_SECRET_ACCESS_KEY_FILE=/run/secrets/s3-secret \
    --env ORION_DB_MAX_CONNECTIONS=2 \
    --env ORION_MIGRATION_TIMEOUT_SECONDS=60 \
    --env ORION_SHUTDOWN_TIMEOUT_SECONDS=10 \
    --env ORION_LOCK_KEY="monitor-${RUN_ID}" \
    --volume "${WORK}/secrets:/run/secrets:ro" \
    "${SERVER_IMAGE}" >/dev/null
  SERVER_STARTED=1
}

wait_ready() {
  local expected="$1" attempt output
  for attempt in $(seq 1 60); do
    if output="$(probe)" && [[ "${output}" == "${expected}" ]]; then
      return 0
    fi
    sleep 1
  done
  printf 'blackbox did not return probe_success %s\n' "${expected}" >&2
  docker logs --tail 20 orion2-server-1 >&2 || true
  docker logs --tail 10 orion2-blackbox-1 >&2 || true
  return 1
}

probe() {
  python3 - <<'PY'
import urllib.parse
import urllib.request

query = urllib.parse.urlencode({
    "target": "http://127.0.0.1:8080/v1/ready",
    "module": "http_loopback_ready",
})
try:
    with urllib.request.urlopen(f"http://127.0.0.1:9115/probe?{query}", timeout=5) as response:
        body = response.read().decode("utf-8")
    for line in body.splitlines():
        if line.startswith("probe_success "):
            print(line.rsplit(" ", 1)[1])
            break
except Exception:
    pass
PY
}

start_server
for _ in $(seq 1 60); do
  if timeout 10 docker exec orion2-server-1 orion-server health-check --ready >/dev/null 2>&1; then
    break
  fi
  sleep 1
done
timeout 30 docker run --detach --name orion2-blackbox-1 --network host \
  --label "orion2.test.run_id=${RUN_ID}" --label "orion2.test.owner=pt01-03" \
  --volume "${ROOT}/deploy/blackbox.yaml:/etc/blackbox.yml:ro" \
  prom/blackbox-exporter:v0.27.0@sha256:a50c4c0eda297baa1678cd4dc4712a67fdea713b832d43ce7fcc5f9bea05094d \
  --config.file=/etc/blackbox.yml --web.listen-address=127.0.0.1:9115 >/dev/null
BLACKBOX_STARTED=1
wait_ready 1

if [[ "${MODE}" == "stack" ]]; then
  docker run --rm --user 0 \
    --volume "${WORK}:${WORK}" \
    --volume "${ROOT}/scripts/deploy/monitor.sh:/usr/local/bin/monitor.sh:ro" \
    --env ORION_MONITOR_OPS_ENV="${WORK}/ops.env" \
    --env ORION_MONITOR_FIXTURE="${WORK}/fixture.json" \
    --entrypoint /bin/bash "${SERVER_IMAGE}" /usr/local/bin/monitor.sh signals
  docker run --rm --user 0 \
    --volume "${WORK}:${WORK}" \
    --volume "${ROOT}/scripts/deploy/monitor.sh:/usr/local/bin/monitor.sh:ro" \
    --env ORION_MONITOR_OPS_ENV="${WORK}/ops.env" \
    --entrypoint /bin/bash "${SERVER_IMAGE}" /usr/local/bin/monitor.sh publish
  chmod 0711 "${WORK}"
  [[ -z "$(docker ps -aq --filter 'name=^/orion2-node-exporter-1$')" ]] || { printf 'node-exporter container name is already in use\n' >&2; exit 1; }
  [[ -z "$(docker ps -aq --filter 'name=^/orion2-prometheus-1$')" ]] || { printf 'Prometheus container name is already in use\n' >&2; exit 1; }
  timeout 30 docker run --detach --name orion2-node-exporter-1 --network host \
    --user 65534:65534 \
    --label "orion2.test.run_id=${RUN_ID}" --label "orion2.test.owner=pt01-03" \
    --volume "${WORK}/ops/current:/var/lib/orion2/monitor:ro" \
    prom/node-exporter:v1.10.2@sha256:3ac34ce007accad95afed72149e0d2b927b7e42fd1c866149b945b84737c62c3 \
    --collector.disable-defaults --collector.textfile \
    --collector.textfile.directory=/var/lib/orion2/monitor \
    --web.listen-address=127.0.0.1:9100 >/dev/null
  NODE_STARTED=1
  timeout 30 docker run --detach --name orion2-prometheus-1 --network host \
    --user 65534:65534 \
    --label "orion2.test.run_id=${RUN_ID}" --label "orion2.test.owner=pt01-03" \
    --volume "${ROOT}/deploy/prometheus.yaml:/etc/prometheus/prometheus.yml:ro" \
    --volume "${ROOT}/deploy/alerts.yaml:/etc/prometheus/alerts.yaml:ro" \
    --volume "${PROMETHEUS_VOLUME}:/prometheus" \
    prom/prometheus:v3.7.3@sha256:49214755b6153f90a597adcbff0252cc61069f8ab69ce8411285cd4a560e8038 \
    --config.file=/etc/prometheus/prometheus.yml \
    --storage.tsdb.path=/prometheus \
    --storage.tsdb.retention.time=7d \
    --storage.tsdb.retention.size=1GiB \
    --web.listen-address=127.0.0.1:9090 >/dev/null
  PROMETHEUS_STARTED=1
  python3 - <<'PY'
import json
import time
import urllib.parse
import urllib.request


def get(path, query=None):
    url = f"http://127.0.0.1:9090{path}"
    if query is not None:
        url += "?" + urllib.parse.urlencode(query)
    with urllib.request.urlopen(url, timeout=2) as response:
        document = json.load(response)
    assert document["status"] == "success"
    return document["data"]


for _ in range(60):
    try:
        targets = get("/api/v1/targets?state=active")["activeTargets"]
        healthy = {target["labels"].get("job") for target in targets if target["health"] == "up"}
        if healthy == {"blackbox", "node-exporter"}:
            break
    except (OSError, KeyError, AssertionError):
        pass
    time.sleep(1)
else:
    raise SystemExit("Prometheus targets did not become ready")
assert len(targets) == 2
blackbox = next(target for target in targets if target["labels"].get("job") == "blackbox")
assert blackbox["scrapeUrl"].startswith("http://127.0.0.1:9115/probe?")
for query in ("probe_success", "orion_monitor_snapshot_valid"):
    result = get("/api/v1/query", {"query": query})["result"]
    assert result and all(float(sample["value"][1]) == 1 for sample in result), (query, result)
flags = get("/api/v1/status/flags")
assert flags["storage.tsdb.retention.time"] in {"7d", "1w"}
assert flags["storage.tsdb.retention.size"] == "1GiB"
print("monitor stack targets ok")
PY
  check_listener() {
    local container="$1" expected="$2"
    docker run --rm -i --pid "container:${container}" \
      --network "container:${container}" --user 0 --cap-add SYS_PTRACE \
      --entrypoint python3 "${SERVER_IMAGE}" - "${expected}" <<'PY'
import re
import subprocess
import sys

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
assert listeners == {sys.argv[1]}, (listeners, allowed)
print("monitor stack listener ok")
PY
  }
  check_listener orion2-server-1 127.0.0.1:8080
  check_listener orion2-blackbox-1 127.0.0.1:9115
  check_listener orion2-node-exporter-1 127.0.0.1:9100
  check_listener orion2-prometheus-1 127.0.0.1:9090
  printf 'monitor stack smoke ok\n'
  exit 0
fi

python3 -m http.server 0 --bind 192.168.1.30 >/dev/null 2>&1 &
OUTSIDE_PID=$!
ORION_MONITOR_OPS_ENV="${WORK}/ops.env" "${ROOT}/scripts/deploy/monitor.sh" check-listeners
ORION_MONITOR_OPS_ENV="${WORK}/ops.env" ORION_MONITOR_INTERVAL_SECONDS=1 \
  ORION_SHUTDOWN_TIMEOUT_SECONDS=1 "${ROOT}/scripts/deploy/monitor.sh" run &
MONITOR_PID=$!
sleep 2
timeout 15 docker stop -t 2 orion2-server-1 >/dev/null
docker rm orion2-server-1 >/dev/null
SERVER_STARTED=0
timeout 30 docker run --detach --name orion2-server-1 --network host \
  --label "orion2.test.run_id=${RUN_ID}" --label "orion2.test.owner=pt01-03" \
  --entrypoint /bin/sh "${SERVER_IMAGE}" -c 'trap "" TERM; while true; do sleep 1; done' >/dev/null
SERVER_STARTED=1
timeout 15 docker stop -t 5 orion2-server-1 >/dev/null
wait_ready 0
docker rm orion2-server-1 >/dev/null
SERVER_STARTED=0
start_server
wait_ready 1
sleep 2
kill "${MONITOR_PID}"
wait "${MONITOR_PID}" || true
MONITOR_PID=""
python3 - "${WORK}" <<'PY'
import json
from pathlib import Path
import sys

root = Path(sys.argv[1])
events = [json.loads(line) for line in (root / "ops/current/monitor-signals.jsonl").read_text(encoding="utf-8").splitlines()]
assert len(events) <= 64
required = {"container_exit", "container_restart", "shutdown_deadline", "dependency"}
actual_types = {event["type"] for event in events}
assert required <= actual_types, f"missing event types: {sorted(required - actual_types)}; got {sorted(actual_types)}"
assert all(set(event) <= {"type", "service", "status", "recorded_at", "dependency_kind"} for event in events)
assert all(event.get("dependency_kind") in (None, "readiness") for event in events)
snapshot = root / "ops/current/orion-monitor.prom"
assert snapshot.read_text(encoding="utf-8").endswith("orion_monitor_snapshot_valid 1\n")
assert not (root / "ops/current/.orion-monitor.prom.tmp").exists()
assert not (root / "ops/current/monitor-signals.tmp").exists()
PY
printf 'monitor signals smoke ok\n'
