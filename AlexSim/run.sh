#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
COMPOSE_FILE="$REPO_ROOT/docker/docker-compose.yml"

PORT="${ALEXSIM_PORT:-4800}"
PROFILE_FLAG=""
BUILD_LABEL="debug (cached)"

while [[ $# -gt 0 ]]; do
  case "$1" in
    -p|--port)
      PORT="${2:?missing port number}"
      shift 2
      ;;
    --release)
      PROFILE_FLAG="--release"
      BUILD_LABEL="release"
      shift
      ;;
    -h|--help)
      cat <<EOF
Usage: $(basename "$0") [--port PORT] [--release]

Builds and starts AlexSim inside the y2-dev Docker container and exposes
the simulator on http://127.0.0.1:PORT.

Options:
  -p, --port PORT   Host & container HTTP/WebSocket port (default: \$ALEXSIM_PORT or 4800)
      --release     Build with Cargo release optimizations
EOF
      exit 0
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 1
      ;;
  esac
done

echo "Starting AlexSim ($BUILD_LABEL) inside y2-dev..."
echo "Open in browser: http://127.0.0.1:${PORT}"

DOCKER_RUN_ARGS=(
  -f "$COMPOSE_FILE"
  run --rm
  -p "127.0.0.1:${PORT}:${PORT}"
  -e "ALEXSIM_PORT=${PORT}"
  -e "ALEXSIM_HOST_ROOT=${REPO_ROOT}"
)

if [[ ! -t 0 ]]; then
  DOCKER_RUN_ARGS+=(--no-TTY)
fi

exec docker compose "${DOCKER_RUN_ARGS[@]}" y2-dev \
  bash -lc "cd /work/AlexSim && exec cargo run ${PROFILE_FLAG} -- --port ${PORT}"
