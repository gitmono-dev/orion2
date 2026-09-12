#!/usr/bin/env bash
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/common.sh"

derived_names
containers="$(docker ps -a --filter "label=orion2.test.run_id=${RUN_ID}" --format '{{.ID}}' || true)"
volumes="$(docker volume ls --filter "label=orion2.test.run_id=${RUN_ID}" --format '{{.Name}}' || true)"
networks="$(docker network ls --filter "label=orion2.test.run_id=${RUN_ID}" --format '{{.ID}}' || true)"
if [[ -n "${containers}" || -n "${volumes}" || -n "${networks}" ]]; then
  echo "owned resources remain for RUN_ID=${RUN_ID}" >&2
  echo "containers: ${containers}" >&2
  echo "volumes: ${volumes}" >&2
  echo "networks: ${networks}" >&2
  exit 1
fi
if [[ -f "${MANIFEST_FILE}" ]]; then
  echo "manifest still present: ${MANIFEST_FILE}" >&2
  exit 1
fi
echo "cleaned: ${RUN_ID}"
