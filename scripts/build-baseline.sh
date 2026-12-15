#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MODE="auto"
RESUME_STAGE=""

usage() {
    cat <<'EOF'
Usage: scripts/build-baseline.sh [options]

Build the Y2Linux + Y2Allen public baseline image and verify ARM ELFs & rootfs.

Options:
  (default)             Smart incremental resume (--resume buildroot when cached
                        and kernel inputs are unchanged; --resume kernel if only
                        kernel inputs changed; full clean build otherwise)
  --clean               Wipe out/y2-build and run a full scratch build
  --resume <stage>      Force build.py --resume <kernel|buildroot|artifacts>
  -h, --help            Show this help
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --clean)
            MODE="clean"
            shift
            ;;
        --resume)
            if [ "$#" -lt 2 ] || [ -z "${2:-}" ]; then
                echo "ERROR: --resume requires a stage (kernel, buildroot, or artifacts)" >&2
                exit 2
            fi
            MODE="resume"
            RESUME_STAGE="$2"
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "ERROR: Unknown option: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

SECONDS=0

RELEASE_VERSION="${Y2_RELEASE_VERSION:-}"
if [ -z "${RELEASE_VERSION}" ]; then
    BRANCH="$(git -C "${ROOT_DIR}" rev-parse --abbrev-ref HEAD 2>/dev/null || echo "")"
    if [[ "${BRANCH}" == release/* ]]; then
        RELEASE_VERSION="${BRANCH#release/}-local"
    else
        SHORT_SHA="$(git -C "${ROOT_DIR}" rev-parse --short=7 HEAD 2>/dev/null || echo "dev")"
        RELEASE_VERSION="dev-${SHORT_SHA}"
    fi
fi

# Keep macOS Finder metadata out of upstream git trees (build.py refuses dirty trees).
find "${ROOT_DIR}/upstream/Y2Linux" "${ROOT_DIR}/upstream/Y2Reborn" -name .DS_Store -delete 2>/dev/null || true

"${ROOT_DIR}/scripts/dev-shell.sh" bash -euo pipefail -c '
MODE="$1"
RESUME_STAGE="$2"
RELEASE_VERSION="$3"
cd /work/upstream/Y2Linux
find /work/upstream/Y2Linux /work/upstream/Y2Reborn -name .DS_Store -delete 2>/dev/null || true

if [ ! -f .cache/sources/linux-6.18/Makefile ]; then
    echo "==> Preparing locked Y2Linux build environment and sources"
    python3 -m tools.production.prepare
fi

BUILD_ARGS=(--output out/y2-build --public)
if [ "${MODE}" = "clean" ]; then
    echo "==> Build mode: clean scratch build (wiping out/y2-build)"
    rm -rf out/y2-build
elif [ "${MODE}" = "resume" ]; then
    echo "==> Build mode: explicit resume (--resume ${RESUME_STAGE})"
    BUILD_ARGS+=(--resume "${RESUME_STAGE}")
else
    if [ -f out/y2-build/buildroot/.config ] \
        && [ -d out/y2-build/kernel ] \
        && [ -f out/y2-build/y2-observer ]; then
        AUTO_STAGE="$(python3 - <<'\''PY'\''
import subprocess
from pathlib import Path
from tools.production.build import kernel_inputs_hash, PROJECT

out = PROJECT / "out/y2-build"
k_hash = kernel_inputs_hash(PROJECT, "HEAD")
k_file = out / "kernel-inputs.sha256"
c_file = out / "kernel-source-commit"

match = False
if k_file.is_file() and k_file.read_text().strip() == k_hash:
    match = True
elif c_file.is_file():
    try:
        match = (kernel_inputs_hash(PROJECT, c_file.read_text().strip()) == k_hash)
    except subprocess.CalledProcessError:
        match = False

print("buildroot" if match else "kernel")
PY
)"
        echo "==> Build mode: smart incremental (--resume ${AUTO_STAGE})"
        BUILD_ARGS+=(--resume "${AUTO_STAGE}")
    else
        echo "==> Build mode: initial clean build (no cached Buildroot workspace)"
        rm -rf out/y2-build
    fi
fi

echo "==> Release version: ${RELEASE_VERSION}"
echo "==> Running Y2Linux production baseline build"
Y2_RELEASE_VERSION="${RELEASE_VERSION}" python3 tools/production/build.py "${BUILD_ARGS[@]}"

TARGET="/work/upstream/Y2Linux/out/y2-build/buildroot/target"
ROOTFS="/work/upstream/Y2Linux/out/y2-build/buildroot/images/rootfs.ext4"
BOOTIMG="/work/upstream/Y2Linux/out/y2-build/BOOTIMG.img"
RECOVERY="/work/upstream/Y2Linux/out/y2-build/RECOVERY.img"
VERSIONS="/work/upstream/Y2Linux/out/y2-build/versions.json"

echo "==> Verifying ARM ELF ABI and dependency closure (check_elf.py)"
python3 tools/production/check_elf.py "${TARGET}"

OUT_ART="/work/artifacts/baseline"
rm -rf "${OUT_ART}"
mkdir -p "${OUT_ART}"
cp -f "${BOOTIMG}" "${OUT_ART}/BOOTIMG.img"
cp -f "${ROOTFS}" "${OUT_ART}/Y2ROOT.img"
cp -f "${VERSIONS}" "${OUT_ART}/versions.json"
if [ -f "${RECOVERY}" ]; then
    cp -f "${RECOVERY}" "${OUT_ART}/RECOVERY.img"
fi

echo "==> Verifying Y2ROOT.img contents via debugfs"
debugfs -R "stat /usr/sbin/y2-companion" "${OUT_ART}/Y2ROOT.img" | grep -q "Type: regular"
for link in /usr/bin/y2-gifts /usr/bin/y2-backup /usr/bin/y2-restore; do
    debugfs -R "stat ${link}" "${OUT_ART}/Y2ROOT.img" | grep -q "Type: symlink"
done
debugfs -R "stat /usr/sbin/y2-update-core" "${OUT_ART}/Y2ROOT.img" | grep -q "Type: regular"
for m3file in /etc/init.d/S03y2-companion /etc/init.d/S55crond /etc/init.d/S56tailscaled /etc/profile.d/y2allen-tz.sh; do
    debugfs -R "stat ${m3file}" "${OUT_ART}/Y2ROOT.img" | grep -q "Type: regular"
done
(debugfs -R "stat /usr/bin/crontab" "${OUT_ART}/Y2ROOT.img" >/dev/null 2>&1 || debugfs -R "stat /usr/sbin/crond" "${OUT_ART}/Y2ROOT.img" >/dev/null 2>&1)

echo "==> Verifying Milestone 4 & 5 Tailscale and SSH binaries"
debugfs -R "stat /usr/sbin/tailscale.combined" "${OUT_ART}/Y2ROOT.img" | grep -q "Type: regular"
debugfs -R "stat /usr/sbin/tailscaled" "${OUT_ART}/Y2ROOT.img" | grep -q "Type: symlink"
debugfs -R "stat /usr/bin/tailscale" "${OUT_ART}/Y2ROOT.img" | grep -q "Type: symlink"
debugfs -R "stat /usr/sbin/dropbear" "${OUT_ART}/Y2ROOT.img" | grep -q "Type: regular"
qemu-arm -cpu cortex-a7 "${TARGET}/usr/bin/tailscale" --version

echo "==> Verifying Milestone 3 kernel CONFIG_TUN=y and MTP exclusions"
grep -q "^CONFIG_TUN=y$" /work/upstream/Y2Linux/out/y2-build/kernel/.config
strings "${TARGET}/usr/sbin/umtprd" | grep -q "\.gift_vault"
strings "${TARGET}/usr/sbin/umtprd" | grep -q "\.staging"

VERSIONS_JSON="$(debugfs -R "cat /etc/y2linux/versions.json" "${OUT_ART}/Y2ROOT.img")"
VERSIONS_JSON="${VERSIONS_JSON}" EXPECTED_VERSION="${RELEASE_VERSION}" python3 - <<'\''PY'\''
import json, os
data = json.loads(os.environ["VERSIONS_JSON"])
actual = data.get("release_version")
expected = os.environ["EXPECTED_VERSION"]
if actual != expected:
    raise SystemExit(f"ERROR: /etc/y2linux/versions.json release_version={actual!r}, expected {expected!r}")
print(f"Verified /etc/y2linux/versions.json release_version={actual}")
PY

CHANNEL_JSON="$(debugfs -R "cat /etc/y2linux/update-channel.json" "${OUT_ART}/Y2ROOT.img")"
echo "${CHANNEL_JSON}" | grep -q "cbehn/Y2Allen"
if echo "${CHANNEL_JSON}" | grep -q "SchulzCode"; then
    echo "ERROR: update-channel.json still references SchulzCode" >&2
    exit 1
fi

TRUST_JSON="$(debugfs -R "cat /etc/y2linux/update-trust.json" "${OUT_ART}/Y2ROOT.img")"
echo "${TRUST_JSON}" | grep -q "y2allen-development-20261213"
echo "${TRUST_JSON}" | grep -q "y2allen-release-20261213"
if echo "${TRUST_JSON}" | grep -q "platform-v1-"; then
    echo "ERROR: update-trust.json still contains upstream SchulzCode keys" >&2
    exit 1
fi

ls -lh "${OUT_ART}"
' _ "${MODE}" "${RESUME_STAGE}" "${RELEASE_VERSION}"

ELAPSED="${SECONDS}"
echo "==> Baseline build & verification PASSED in $((ELAPSED / 60))m $((ELAPSED % 60))s"
