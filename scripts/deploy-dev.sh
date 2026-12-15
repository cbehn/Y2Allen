#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
HOST="10.42.0.1"
BUILD_ONLY=0
NO_RESTART=0
TARGET_ARG=""

usage() {
    cat <<'EOF'
Usage: scripts/deploy-dev.sh [options] <companion|platform|reborn|all>

Incrementally cross-compile a component inside y2-dev using the cached Buildroot
SDK + persistent CARGO_TARGET_DIR, stage ARMv7 binaries in artifacts/dev-deploy/,
and push them over SSH onto a booted Y2 (unless --build-only is specified).

Options:
  --host <host>   Target Y2 SSH host/IP (default: 10.42.0.1 USB Ethernet)
  --build-only    Cross-compile and verify ARMv7 ELFs without pushing over SSH
  --no-restart    Push binaries without restarting S90reborn
  -h, --help      Show this help
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --host)
            if [ "$#" -lt 2 ] || [ -z "${2:-}" ]; then
                echo "ERROR: --host requires an argument" >&2
                exit 2
            fi
            HOST="$2"
            shift 2
            ;;
        --build-only)
            BUILD_ONLY=1
            shift
            ;;
        --no-restart)
            NO_RESTART=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        -*)
            echo "ERROR: Unknown option: $1" >&2
            usage >&2
            exit 2
            ;;
        *)
            if [ -n "${TARGET_ARG}" ]; then
                echo "ERROR: Unexpected extra target argument: $1" >&2
                usage >&2
                exit 2
            fi
            TARGET_ARG="$1"
            shift
            ;;
    esac
done

case "${TARGET_ARG}" in
    companion|platform|reborn|all) ;;
    "")
        echo "ERROR: Missing target (<companion|platform|reborn|all>)" >&2
        usage >&2
        exit 2
        ;;
    *)
        echo "ERROR: Invalid target '${TARGET_ARG}' (expected companion, platform, reborn, or all)" >&2
        usage >&2
        exit 2
        ;;
esac

SECONDS=0
STAGE_DIR="${ROOT_DIR}/artifacts/dev-deploy"

"${ROOT_DIR}/scripts/dev-shell.sh" bash -euo pipefail -c '
TARGET_ARG="$1"
BUILD_ROOT="/work/upstream/Y2Linux/out/y2-build/buildroot"
GLOBAL_HOST="${BUILD_ROOT}/host"
CACHE_ROOT="/work/upstream/Y2Linux/.cache/cargo-target"
STAGE_DIR="/work/artifacts/dev-deploy"

if [ ! -x "${GLOBAL_HOST}/bin/arm-linux-gcc" ]; then
    echo "ERROR: Cached Buildroot SDK not found at ${GLOBAL_HOST}/bin/arm-linux-gcc." >&2
    echo "Run ./scripts/build-baseline.sh once to populate out/y2-build/." >&2
    exit 1
fi

rm -rf "${STAGE_DIR}"
mkdir -p "${STAGE_DIR}" "${CACHE_ROOT}"

build_companion() {
    echo "==> Cross-compiling y2-companion (incremental)"
    mkdir -p "${CACHE_ROOT}/y2-companion"
    (
        cd /work/y2-companion
        CARGO_TARGET_DIR="${CACHE_ROOT}/y2-companion" \
        Y2_BUILDROOT_OUTPUT="${BUILD_ROOT}" \
        Y2_BUILDROOT_HOST="${GLOBAL_HOST}" \
        sh tools/cross.sh
    )
    cp -f "${CACHE_ROOT}/y2-companion/armv7-unknown-linux-gnueabihf/release/y2-companion" "${STAGE_DIR}/y2-companion"
}

build_platform() {
    echo "==> Cross-compiling y2-platform + y2-radiod (incremental)"
    local sdk="${GLOBAL_HOST}"
    if [ -x "${BUILD_ROOT}/per-package/y2-platform/host/bin/arm-linux-gcc" ]; then
        sdk="${BUILD_ROOT}/per-package/y2-platform/host"
    fi
    mkdir -p "${CACHE_ROOT}/y2-platform"
    (
        cd /work/upstream/Y2Linux/platform
        CARGO_TARGET_DIR="${CACHE_ROOT}/y2-platform" \
        Y2_CARGO_VENDOR_DIR="/work/upstream/Y2Linux/platform/vendor" \
        Y2_BUILDROOT_OUTPUT="${BUILD_ROOT}" \
        Y2_BUILDROOT_HOST="${sdk}" \
        sh tools/cross.sh
    )
    cp -f "${CACHE_ROOT}/y2-platform/armv7-unknown-linux-gnueabihf/release/y2-platform" "${STAGE_DIR}/y2-platform"
    cp -f "${CACHE_ROOT}/y2-platform/armv7-unknown-linux-gnueabihf/release/y2-radiod" "${STAGE_DIR}/y2-radiod"
}

build_reborn() {
    echo "==> Cross-compiling reborn + rebornctl + libreborn_media.so (incremental)"
    local sdk="${GLOBAL_HOST}"
    if [ -x "${BUILD_ROOT}/per-package/reborn/host/bin/arm-linux-gcc" ]; then
        sdk="${BUILD_ROOT}/per-package/reborn/host"
    fi
    mkdir -p "${CACHE_ROOT}/reborn"
    local reborn_rev
    reborn_rev="$(git -C /work/upstream/Y2Reborn rev-parse HEAD)"
    (
        cd /work/upstream/Y2Reborn
        CARGO_TARGET_DIR="${CACHE_ROOT}/reborn" \
        Y2_CARGO_VENDOR_DIR="/work/upstream/Y2Reborn/vendor" \
        REBORN_BUILD_ID="${reborn_rev}" \
        Y2_BUILDROOT_OUTPUT="${BUILD_ROOT}" \
        Y2_BUILDROOT_HOST="${sdk}" \
        sh tools/build/cross.sh
    )
    cp -f "${CACHE_ROOT}/reborn/armv7-unknown-linux-gnueabihf/release/reborn" "${STAGE_DIR}/reborn"
    cp -f "${CACHE_ROOT}/reborn/armv7-unknown-linux-gnueabihf/release/rebornctl" "${STAGE_DIR}/rebornctl"
    local media_so
    media_so="$(find "${CACHE_ROOT}/reborn/armv7-unknown-linux-gnueabihf/release/build" -type f -name libreborn_media.so -printf '\''%T@ %p\n'\'' | sort -nr | head -n 1 | cut -d'\'' '\'' -f2-)"
    if [ -z "${media_so}" ] || [ ! -f "${media_so}" ]; then
        echo "ERROR: Missing libreborn_media.so under ${CACHE_ROOT}/reborn" >&2
        exit 1
    fi
    cp -f "${media_so}" "${STAGE_DIR}/libreborn_media.so"
}

case "${TARGET_ARG}" in
    companion) build_companion ;;
    platform) build_platform ;;
    reborn) build_reborn ;;
    all)
        build_companion
        build_platform
        build_reborn
        ;;
esac

echo "==> Verifying staged ARMv7 ELFs"
for bin in "${STAGE_DIR}"/*; do
    file "${bin}" | grep -q "ARM, EABI5"
    ls -lh "${bin}"
done
' _ "${TARGET_ARG}"

if [ "${BUILD_ONLY}" -eq 1 ]; then
    ELAPSED="${SECONDS}"
    echo "==> Build-only complete in $((ELAPSED / 60))m $((ELAPSED % 60))s (staged at ${STAGE_DIR})"
    exit 0
fi

SSH_OPTS=(-o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=accept-new)
echo "==> Checking SSH connectivity to root@${HOST}..."
if ! ssh "${SSH_OPTS[@]}" "root@${HOST}" true; then
    echo "ERROR: SSH to root@${HOST} failed." >&2
    exit 1
fi

WAS_RO="$(ssh "${SSH_OPTS[@]}" "root@${HOST}" 'awk '\''$2 == "/" { print ($4 ~ /(^|,)ro(,|$)/) ? "1" : "0"; exit }'\'' /proc/mounts')"
restore_ro() {
    if [ "${WAS_RO:-0}" = "1" ]; then
        ssh "${SSH_OPTS[@]}" "root@${HOST}" "sync && mount -o remount,ro /" >/dev/null 2>&1 || true
    fi
}
trap restore_ro EXIT

if [ "${WAS_RO}" = "1" ]; then
    echo "==> Remounting Y2 rootfs read-write for dev deploy"
    ssh "${SSH_OPTS[@]}" "root@${HOST}" "mount -o remount,rw /"
fi

push_bin() {
    local src="$1"
    local dst="$2"
    echo "--> Deploying $(basename "${src}") -> ${dst}"
    ssh "${SSH_OPTS[@]}" "root@${HOST}" "mkdir -p '$(dirname "${dst}")' && cat > '${dst}.devnew' && chmod 0755 '${dst}.devnew' && mv -f '${dst}.devnew' '${dst}'" < "${src}"
}

if [ "${TARGET_ARG}" = "companion" ] || [ "${TARGET_ARG}" = "all" ]; then
    push_bin "${STAGE_DIR}/y2-companion" "/usr/sbin/y2-companion"
    ssh "${SSH_OPTS[@]}" "root@${HOST}" '
        mkdir -p /usr/bin
        ln -sfn ../sbin/y2-companion /usr/bin/y2-gifts
        ln -sfn ../sbin/y2-companion /usr/bin/y2-backup
        ln -sfn ../sbin/y2-companion /usr/bin/y2-restore
        /usr/sbin/y2-companion --version
    '
fi

if [ "${TARGET_ARG}" = "platform" ] || [ "${TARGET_ARG}" = "all" ]; then
    push_bin "${STAGE_DIR}/y2-platform" "/usr/sbin/y2-platform"
    push_bin "${STAGE_DIR}/y2-radiod" "/usr/sbin/y2-radiod"
    ssh "${SSH_OPTS[@]}" "root@${HOST}" "/usr/sbin/y2-platform --help >/dev/null"
fi

if [ "${TARGET_ARG}" = "reborn" ] || [ "${TARGET_ARG}" = "all" ]; then
    if [ "${NO_RESTART}" -eq 0 ]; then
        echo "==> Stopping S90reborn"
        ssh "${SSH_OPTS[@]}" "root@${HOST}" "/etc/init.d/S90reborn stop || true"
    fi
    push_bin "${STAGE_DIR}/reborn" "/usr/bin/reborn"
    push_bin "${STAGE_DIR}/rebornctl" "/usr/bin/rebornctl"
    push_bin "${STAGE_DIR}/libreborn_media.so" "/usr/lib/reborn/libreborn_media.so"
    if [ "${NO_RESTART}" -eq 0 ]; then
        echo "==> Starting S90reborn"
        ssh "${SSH_OPTS[@]}" "root@${HOST}" "/etc/init.d/S90reborn start"
    fi
fi

ssh "${SSH_OPTS[@]}" "root@${HOST}" "sync"

ELAPSED="${SECONDS}"
echo "==> Dev deploy (${TARGET_ARG}) to ${HOST} complete in $((ELAPSED / 60))m $((ELAPSED % 60))s"
