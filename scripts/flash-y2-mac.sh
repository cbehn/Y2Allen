#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MTK_BIN="${Y2_MTK_BIN:-${ROOT_DIR}/private/tools/mtkclient-venv/bin/mtk}"
PKG_DIR="${Y2_FIRST_INSTALL_DIR:-${ROOT_DIR}/artifacts/first-install}"
BACKUP_DIR="${ROOT_DIR}/private/backups/$(date +%Y%m%d-%H%M%S)"

usage() {
    cat <<'EOF'
Usage: scripts/flash-y2-mac.sh [--inspect | --flash-first-install | --restore-stock]

Safe macOS wrapper around mtkclient for the Innioasis Y2 (MT6582).
Writes ONLY BOOTIMG, RECOVERY, ANDROID (Y2ROOT), and USRDATA (Y2DATA).
Never modifies PRELOADER, MBR, EBR1/2, NVRAM, UBOOT/LK, PROTECT_*, SECCFG, FAT, or BMTPOOL.

Modes:
  --inspect              Read-only GPT dump + backup NVRAM, BOOTIMG, RECOVERY to private/backups/
  --flash-first-install  Verify SHA256SUMS + partition bounds, confirm interactively, and flash
                         BOOTIMG, RECOVERY, ANDROID, USRDATA from artifacts/first-install/
EOF
}

if [ "$#" -ne 1 ]; then
    usage >&2
    exit 2
fi

if [ ! -x "${MTK_BIN}" ]; then
    echo "ERROR: mtkclient not found at ${MTK_BIN}" >&2
    exit 1
fi

case "$1" in
    --inspect)
        mkdir -p "${BACKUP_DIR}"
        echo "==> Connect the powered-off Innioasis Y2 via USB now..."
        echo "==> Step 1: Printing EMMC GPT/partition table (read-only)"
        "${MTK_BIN}" printgpt | tee "${BACKUP_DIR}/gpt.txt"
        echo "==> Step 2: Backing up NVRAM (0x400000 + 0x500000), BOOTIMG, RECOVERY to ${BACKUP_DIR}"
        "${MTK_BIN}" ro 0x400000 0x500000 "${BACKUP_DIR}/NVRAM.bin"
        "${MTK_BIN}" ro 0x1d80000 0x1000000 "${BACKUP_DIR}/BOOTIMG.stock.img"
        "${MTK_BIN}" ro 0x2d80000 0x1000000 "${BACKUP_DIR}/RECOVERY.stock.img"
        echo "==> Backup complete: ${BACKUP_DIR}"
        ;;

    --flash-first-install)
        if [ ! -f "${PKG_DIR}/SHA256SUMS" ]; then
            echo "ERROR: Missing ${PKG_DIR}/SHA256SUMS. Run ./scripts/package-first-install.sh first." >&2
            exit 1
        fi
        echo "==> Verifying package checksums in ${PKG_DIR}"
        (cd "${PKG_DIR}" && shasum -a 256 -c SHA256SUMS)

        echo "==> Checking image sizes against verified MT6582 EMMC_USER partition bounds"
        python3 - <<PY
from pathlib import Path
pkg = Path("${PKG_DIR}")
limits = {
    "BOOTIMG.img": 0x1000000,
    "RECOVERY.img": 0x1000000,
    "Y2ROOT.img": 0x33400000,
    "Y2DATA.img": 0x32000000,
}
for name, max_bytes in limits.items():
    size = (pkg / name).stat().st_size
    assert 4096 <= size <= max_bytes, f"{name} size {size} exceeds partition limit {max_bytes}"
    print(f"OK {name}: {size} <= {max_bytes} bytes")
PY

        cat <<EOF

READY TO FLASH INNOASIS Y2 (MT6582 EMMC_USER):
  BOOTIMG  (0x1d80000) <- ${PKG_DIR}/BOOTIMG.img
  RECOVERY (0x2d80000) <- ${PKG_DIR}/RECOVERY.img
  ANDROID  (0x5180000) <- ${PKG_DIR}/Y2ROOT.img
  USRDATA  (0x40380000)<- ${PKG_DIR}/Y2DATA.img

Protected partitions (PRELOADER, NVRAM, LK, PROTECT_*, FAT, etc.) are NOT touched.
Have you already run '--inspect' to back up NVRAM/BOOTIMG/RECOVERY?
EOF
        printf "Type YES to begin flashing: "
        read -r REPLY
        if [ "${REPLY}" != "YES" ]; then
            echo "Aborted."
            exit 1
        fi

        echo "==> Connect the powered-off Innioasis Y2 via USB now..."
        "${MTK_BIN}" wo 0x1d80000 "${PKG_DIR}/BOOTIMG.img"
        "${MTK_BIN}" wo 0x2d80000 "${PKG_DIR}/RECOVERY.img"
        "${MTK_BIN}" wo 0x5180000 "${PKG_DIR}/Y2ROOT.img"
        "${MTK_BIN}" wo 0x40380000 "${PKG_DIR}/Y2DATA.img"

        cat <<'EOF'

==> Flash complete! Unplug USB and power on the Y2.
After first boot finishes setting up Internal Storage, plug USB back in and install the MediaTek radio firmware over USB Ethernet SSH:
  1. Check interface (e.g. enX) and assign host IP: sudo ifconfig <iface> 10.42.0.2 netmask 255.255.255.0
  2. Copy stock v3.2.0 FM system.img & install radio firmware:
     scp private/stock-3.2.0-fm/system.img root@10.42.0.1:/tmp/system.img
     ssh root@10.42.0.1 "y2-platform firmware install /tmp/system.img && rm -f /tmp/system.img"
EOF
        ;;

    -h|--help)
        usage
        ;;

    *)
        usage >&2
        exit 2
        ;;
esac
