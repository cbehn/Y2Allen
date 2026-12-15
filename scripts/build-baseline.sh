#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
RESUME_ARGS=()
if [ "$#" -ge 1 ]; then
    RESUME_ARGS=("$@")
fi

# Keep macOS Finder metadata out of upstream git trees (build.py refuses dirty trees).
find "${ROOT_DIR}/upstream/Y2Linux" "${ROOT_DIR}/upstream/Y2Reborn" -name .DS_Store -delete 2>/dev/null || true

"${ROOT_DIR}/scripts/dev-shell.sh" bash -euo pipefail -c '
cd /work/upstream/Y2Linux
find /work/upstream/Y2Linux /work/upstream/Y2Reborn -name .DS_Store -delete 2>/dev/null || true

if [ "${1:-}" != "--resume" ]; then
    rm -rf out/y2-build
fi

if [ ! -f .cache/sources/linux-6.18/Makefile ]; then
    echo "==> Preparing locked Y2Linux build environment and sources"
    python3 -m tools.production.prepare
fi

echo "==> Running Y2Linux production baseline build (--public)"
python3 tools/production/build.py --output out/y2-build --public "$@"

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
for m3file in /etc/init.d/S03y2-companion /etc/init.d/S55crond /etc/profile.d/y2allen-tz.sh; do
    debugfs -R "stat ${m3file}" "${OUT_ART}/Y2ROOT.img" | grep -q "Type: regular"
done
(debugfs -R "stat /usr/bin/crontab" "${OUT_ART}/Y2ROOT.img" >/dev/null 2>&1 || debugfs -R "stat /usr/sbin/crond" "${OUT_ART}/Y2ROOT.img" >/dev/null 2>&1)

echo "==> Verifying Milestone 3 kernel CONFIG_TUN=y and MTP exclusions"
grep -q "^CONFIG_TUN=y$" /work/upstream/Y2Linux/out/y2-build/kernel/.config
strings "${TARGET}/usr/sbin/umtprd" | grep -q "\.gift_vault"
strings "${TARGET}/usr/sbin/umtprd" | grep -q "\.staging"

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
echo "==> Baseline build & verification PASSED"
' -- ${RESUME_ARGS[@]+"${RESUME_ARGS[@]}"}
