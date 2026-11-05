#!/usr/bin/env bash
# Shared helpers for PT01-03 test-infra scripts.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
ENV_FILE="${ROOT}/.env.test"
COMPOSE_FILE="${ROOT}/docker-compose.test.yml"
DEADLINE_SECS="${ORION_TEST_DEADLINE_SECS:-120}"
DEADLINE_END=""

begin_deadline() {
  if ! [[ "${DEADLINE_SECS}" =~ ^[1-9][0-9]*$ ]]; then
    echo "ORION_TEST_DEADLINE_SECS must be a positive integer" >&2
    exit 1
  fi
  if (( DEADLINE_SECS > 120 )); then
    DEADLINE_SECS=120
  fi
  DEADLINE_END="$(( $(date +%s) + DEADLINE_SECS ))"
  export DEADLINE_SECS DEADLINE_END
}

seconds_left() {
  local now left
  if [[ -z "${DEADLINE_END}" ]]; then
    begin_deadline
  fi
  now="$(date +%s)"
  left=$((DEADLINE_END - now))
  if (( left < 1 )); then
    echo 0
    return
  fi
  echo "${left}"
}

require_run_id() {
  if [[ -z "${RUN_ID:-}" ]]; then
    echo "RUN_ID is required and must be non-empty" >&2
    exit 1
  fi
  if [[ ! "${RUN_ID}" =~ ^[a-z0-9][a-z0-9-]{0,48}$ ]]; then
    echo "RUN_ID is illegal: ${RUN_ID}" >&2
    exit 1
  fi
}

derived_names() {
  require_run_id
  COMPOSE_PROJECT="orion2-${RUN_ID}"
  ORION_TEST_PG_DB="orion2_$(printf '%s' "${RUN_ID}" | tr '.-' '_')"
  ORION_TEST_PG_USER="orion2"
  ORION_TEST_S3_BUCKET="orion2-${RUN_ID}"
  ORION_TEST_S3_PREFIX="run/${RUN_ID}"
  MANIFEST_DIR="${ROOT}/.tmp/test-infra/${RUN_ID}"
  MANIFEST_FILE="${MANIFEST_DIR}/endpoints.json"
  export COMPOSE_PROJECT ORION_TEST_PG_DB ORION_TEST_PG_USER ORION_TEST_S3_BUCKET ORION_TEST_S3_PREFIX MANIFEST_DIR MANIFEST_FILE
}

load_env_test() {
  if [[ ! -f "${ENV_FILE}" ]]; then
    echo "missing ${ENV_FILE}; copy .env.test.example and use test-only credentials" >&2
    exit 1
  fi
  python3 - "${ENV_FILE}" <<'PY'
from pathlib import Path
import sys
path = Path(sys.argv[1])
required = {
    "ORION_TEST_PG_PASSWORD",
    "ORION_TEST_S3_ACCESS_KEY_ID",
    "ORION_TEST_S3_SECRET_ACCESS_KEY",
}
keys = set()
for line in path.read_text(encoding="utf-8").splitlines():
    if not line or line.startswith("#") or "=" not in line:
        continue
    keys.add(line.split("=", 1)[0].strip())
missing = sorted(required - keys)
if missing:
    raise SystemExit("missing required keys in .env.test: " + ", ".join(missing))
PY
}

load_manifest() {
  derived_names
  if [[ ! -f "${MANIFEST_FILE}" ]]; then
    echo "missing manifest ${MANIFEST_FILE}; run setup.sh first" >&2
    exit 1
  fi
  POSTGRES_HOST="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["postgres"]["host"])' "${MANIFEST_FILE}")"
  POSTGRES_PORT="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["postgres"]["port"])' "${MANIFEST_FILE}")"
  RUSTFS_ENDPOINT="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["rustfs"]["endpoint"])' "${MANIFEST_FILE}")"
  ORION_TEST_S3_BUCKET="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["rustfs"]["bucket"])' "${MANIFEST_FILE}")"
  ORION_TEST_S3_PREFIX="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["rustfs"]["prefix"])' "${MANIFEST_FILE}")"
  export POSTGRES_HOST POSTGRES_PORT RUSTFS_ENDPOINT ORION_TEST_S3_BUCKET ORION_TEST_S3_PREFIX
}

require_owned() {
  local kind="$1" id="$2" owner="$3" run="$4"
  if [[ "${owner}" != "pt01-03" || "${run}" != "${RUN_ID}" ]]; then
    echo "refusing ${kind} ${id}: owner=${owner:-missing} run_id=${run:-missing} (need owner=pt01-03 run_id=${RUN_ID})" >&2
    exit 1
  fi
}

verify_ownership() {
  derived_names
  local id owner run
  while IFS= read -r id; do
    [[ -z "${id}" ]] && continue
    owner="$(docker inspect -f '{{index .Config.Labels "orion2.test.owner"}}' "${id}")"
    run="$(docker inspect -f '{{index .Config.Labels "orion2.test.run_id"}}' "${id}")"
    require_owned container "${id}" "${owner}" "${run}"
  done < <({ docker ps -aq --filter "label=orion2.test.run_id=${RUN_ID}"; docker ps -aq --filter "label=com.docker.compose.project=${COMPOSE_PROJECT}"; } | sort -u)

  while IFS= read -r id; do
    [[ -z "${id}" ]] && continue
    owner="$(docker volume inspect -f '{{index .Labels "orion2.test.owner"}}' "${id}")"
    run="$(docker volume inspect -f '{{index .Labels "orion2.test.run_id"}}' "${id}")"
    require_owned volume "${id}" "${owner}" "${run}"
  done < <({ docker volume ls -q --filter "label=orion2.test.run_id=${RUN_ID}"; docker volume ls -q --filter "label=com.docker.compose.project=${COMPOSE_PROJECT}"; } | sort -u)

  while IFS= read -r id; do
    [[ -z "${id}" ]] && continue
    owner="$(docker network inspect -f '{{index .Labels "orion2.test.owner"}}' "${id}")"
    run="$(docker network inspect -f '{{index .Labels "orion2.test.run_id"}}' "${id}")"
    require_owned network "${id}" "${owner}" "${run}"
  done < <({ docker network ls -q --filter "label=orion2.test.run_id=${RUN_ID}"; docker network ls -q --filter "label=com.docker.compose.project=${COMPOSE_PROJECT}"; } | sort -u)
}

namespace_lines() {
  derived_names
  {
    docker ps -aq --filter "label=orion2.test.run_id=${RUN_ID}" | sed 's/^/container /'
    docker ps -aq --filter "label=com.docker.compose.project=${COMPOSE_PROJECT}" | sed 's/^/container /'
    docker volume ls -q --filter "label=orion2.test.run_id=${RUN_ID}" | sed 's/^/volume /'
    docker volume ls -q --filter "label=com.docker.compose.project=${COMPOSE_PROJECT}" | sed 's/^/volume /'
    docker network ls -q --filter "label=orion2.test.run_id=${RUN_ID}" | sed 's/^/network /'
    docker network ls -q --filter "label=com.docker.compose.project=${COMPOSE_PROJECT}" | sed 's/^/network /'
  } | awk 'NF' | sort -u
}

namespace_occupied() {
  [[ -n "$(namespace_lines)" ]]
}

assert_prefix_absent() {
  derived_names
  local init_id listed
  init_id="$(docker ps -q --filter "label=com.docker.compose.project=${COMPOSE_PROJECT}" --filter "label=com.docker.compose.service=rustfs-init" || true)"
  if [[ -z "${init_id}" ]]; then
    return 0
  fi
  if [[ ! -f "${MANIFEST_FILE}" ]]; then
    echo "rustfs-init still running for ${COMPOSE_PROJECT} but manifest is missing; cannot prove prefix empty" >&2
    exit 1
  fi
  load_manifest
  listed="$(compose exec -T rustfs-init /bin/sh -c "/usr/bin/rc ls rustfs/${ORION_TEST_S3_BUCKET}/${ORION_TEST_S3_PREFIX}/" || true)"
  if [[ -n "$(printf '%s' "${listed}" | tr -d '[:space:]')" ]]; then
    echo "run prefix still present: ${ORION_TEST_S3_PREFIX}" >&2
    printf '%s\n' "${listed}" >&2
    exit 1
  fi
}

compose() {
  derived_names
  docker compose \
    -p "${COMPOSE_PROJECT}" \
    --env-file "${ENV_FILE}" \
    -f "${COMPOSE_FILE}" \
    --profile integration \
    "$@"
}

compose_up() {
  local left
  derived_names
  left="$(seconds_left)"
  if (( left < 1 )); then
    echo "timed out before compose up" >&2
    return 1
  fi
  timeout --signal=TERM "${left}" docker compose \
    -p "${COMPOSE_PROJECT}" \
    --env-file "${ENV_FILE}" \
    -f "${COMPOSE_FILE}" \
    --profile integration \
    up -d "$@"
}

wait_for_service_healthy() {
  local service="$1"
  local now container health
  if [[ -z "${DEADLINE_END}" ]]; then
    begin_deadline
  fi
  while true; do
    now="$(date +%s)"
    if (( now >= DEADLINE_END )); then
      echo "timed out waiting for ${service} to become healthy" >&2
      compose ps >&2 || true
      return 1
    fi
    container="$(compose ps -q "${service}" 2>/dev/null || true)"
    if [[ -n "${container}" ]]; then
      health="$(docker inspect --format '{{if .State.Health}}{{.State.Health.Status}}{{else}}none{{end}}' "${container}" 2>/dev/null || true)"
      if [[ "${health}" == "healthy" ]]; then
        return 0
      fi
    fi
    sleep 2
  done
}

write_manifest() {
  derived_names
  mkdir -p "${MANIFEST_DIR}"
  local pg_port rustfs_port
  pg_port="$(compose port postgres 5432 | awk -F: '{print $NF}')"
  rustfs_port="$(compose port rustfs 9000 | awk -F: '{print $NF}')"
  python3 - "${MANIFEST_FILE}" "${RUN_ID}" "${COMPOSE_PROJECT}" "${pg_port}" "${ORION_TEST_PG_DB}" "${ORION_TEST_PG_USER}" "${rustfs_port}" "${ORION_TEST_S3_BUCKET}" "${ORION_TEST_S3_PREFIX}" <<'PY'
import json, sys
path, run_id, project, pg_port, db, user, rustfs_port, bucket, prefix = sys.argv[1:]
doc = {
    "run_id": run_id,
    "compose_project": project,
    "postgres": {
        "host": "127.0.0.1",
        "port": pg_port,
        "database": db,
        "user": user,
    },
    "rustfs": {
        "endpoint": f"http://127.0.0.1:{rustfs_port}",
        "bucket": bucket,
        "prefix": prefix,
    },
}
with open(path, "w", encoding="utf-8") as fh:
    json.dump(doc, fh, indent=2)
    fh.write("\n")
PY
}
