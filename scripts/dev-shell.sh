#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
COMPOSE_FILE="${ROOT_DIR}/docker/docker-compose.yml"

if [ "$#" -eq 0 ]; then
    exec docker compose -f "${COMPOSE_FILE}" run --rm y2-dev /bin/bash
else
    exec docker compose -f "${COMPOSE_FILE}" run --rm --no-TTY y2-dev "$@"
fi
