#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MTK_BIN="${Y2_MTK_BIN:-${ROOT_DIR}/private/tools/mtkclient-venv/bin/mtk}"
PKG_DIR="${Y2_FIRST_INSTALL_DIR:-${ROOT_DIR}/artifacts/first-install}"
BACKUP_DIR="${ROOT_DIR}/private/backups/$(date +%Y%m%d-%H%M%S)"
MODE=""
AUTO_YES=0
MTK_PORT_ARGS=(--serialport DETECT)

usage() {
    cat <<'EOF'
Usage: scripts/flash-y2-mac.sh [--inspect | --flash-first-install [--yes] | --flash-preserve-data [--yes]] [--libusb]

Safe macOS wrapper around mtkclient for the Innioasis Y2 (MT6582).
Writes ONLY BOOTIMG, RECOVERY, ANDROID (Y2ROOT), and optionally USRDATA (Y2DATA).
Never modifies PRELOADER, MBR, EBR1/2, NVRAM, UBOOT/LK, PROTECT_*, SECCFG, FAT, or BMTPOOL.

Modes:
  --inspect              Read-only GPT dump + backup MBR, EBR1, NVRAM, BOOTIMG, RECOVERY
                         to private/backups/<timestamp>/ in a single USB session
  --flash-first-install  Verify SHA256SUMS + partition bounds and flash BOOTIMG, RECOVERY,
                         ANDROID (Y2ROOT), and USRDATA (Y2DATA) from artifacts/first-install/
  --flash-preserve-data  Verify SHA256SUMS + partition bounds and flash BOOTIMG, RECOVERY,
                         and ANDROID (Y2ROOT) while preserving existing Y2DATA
  --yes                  Skip interactive confirmation prompt
  --libusb               Use direct libusb transport instead of --serialport DETECT
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --inspect|--flash-first-install|--flash-preserve-data)
            if [ -n "${MODE}" ]; then
                echo "ERROR: Specify only one mode." >&2
                usage >&2
                exit 2
            fi
            MODE="$1"
            shift
            ;;
        --yes)
            AUTO_YES=1
            shift
            ;;
        --libusb)
            MTK_PORT_ARGS=()
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "ERROR: Unknown argument: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

if [ -z "${MODE}" ]; then
    usage >&2
    exit 2
fi

if [ ! -x "${MTK_BIN}" ]; then
    echo "ERROR: mtkclient not found at ${MTK_BIN}" >&2
    exit 1
fi

PRELOADER_BIN="${Y2_PRELOADER_BIN:-${ROOT_DIR}/private/stock-3.2.0-fm/preloader_eastaeon82_wet_kk.bin}"
if [ -f "${PRELOADER_BIN}" ]; then
    MTK_PORT_ARGS+=(--preloader "${PRELOADER_BIN}")
fi

verify_package() {
    local check_data="$1"
    if [ ! -f "${PKG_DIR}/SHA256SUMS" ]; then
        echo "ERROR: Missing ${PKG_DIR}/SHA256SUMS. Run ./scripts/package-first-install.sh first." >&2
        exit 1
    fi
    echo "==> Verifying package checksums in ${PKG_DIR}"
    (cd "${PKG_DIR}" && shasum -a 256 -c SHA256SUMS)

    echo "==> Checking image sizes against verified MT6582 EMMC_USER partition bounds"
    python3 - "${PKG_DIR}" "${check_data}" <<'PY'
import sys
from pathlib import Path

pkg = Path(sys.argv[1])
check_data = sys.argv[2] == "1"
limits = {
    "BOOTIMG.img": 0x1000000,
    "RECOVERY.img": 0x1000000,
    "Y2ROOT.img": 0x33400000,
}
if check_data:
    limits["Y2DATA.img"] = 0x32000000

for name, max_bytes in limits.items():
    size = (pkg / name).stat().st_size
    assert 4096 <= size <= max_bytes, f"{name} size {size} exceeds partition limit {max_bytes}"
    print(f"OK {name}: {size} <= {max_bytes} bytes")
PY
}

case "${MODE}" in
    --inspect)
        mkdir -p "${BACKUP_DIR}"
        echo "==> Connect the powered-off Innioasis Y2 via USB now..."
        echo "==> Backing up GPT, MBR, EBR1, NVRAM, BOOTIMG, RECOVERY to ${BACKUP_DIR}"
        INSPECT_CMD="printgpt;ro 0x0 0x80000 ${BACKUP_DIR}/MBR.bin;ro 0x80000 0x80000 ${BACKUP_DIR}/EBR1.bin;ro 0x400000 0x500000 ${BACKUP_DIR}/NVRAM.bin;ro 0x1d80000 0x1000000 ${BACKUP_DIR}/BOOTIMG.stock.img;ro 0x2d80000 0x1000000 ${BACKUP_DIR}/RECOVERY.stock.img;reset"
        "${MTK_BIN}" ${MTK_PORT_ARGS[@]+"${MTK_PORT_ARGS[@]}"} multi "${INSPECT_CMD}" | tee "${BACKUP_DIR}/inspect.log"
        echo "==> Backup complete: ${BACKUP_DIR}"
        ls -lh "${BACKUP_DIR}"
        ;;

    --flash-first-install|--flash-preserve-data)
        WITH_DATA=0
        if [ "${MODE}" = "--flash-first-install" ]; then
            WITH_DATA=1
        fi
        verify_package "${WITH_DATA}"

        BOOT_LEN="$(stat -f '%z' "${PKG_DIR}/BOOTIMG.img")"
        REC_LEN="$(stat -f '%z' "${PKG_DIR}/RECOVERY.img")"
        ROOT_LEN="$(stat -f '%z' "${PKG_DIR}/Y2ROOT.img")"
        DATA_LEN="$(stat -f '%z' "${PKG_DIR}/Y2DATA.img")"

        cat <<EOF

READY TO FLASH INNOASIS Y2 (MT6582 EMMC_USER):
  BOOTIMG  (0x1d80000, ${BOOT_LEN} bytes) <- ${PKG_DIR}/BOOTIMG.img
  RECOVERY (0x2d80000, ${REC_LEN} bytes) <- ${PKG_DIR}/RECOVERY.img
  ANDROID  (0x5180000, ${ROOT_LEN} bytes) <- ${PKG_DIR}/Y2ROOT.img
EOF
        if [ "${WITH_DATA}" -eq 1 ]; then
            echo "  USRDATA  (0x40380000, ${DATA_LEN} bytes) <- ${PKG_DIR}/Y2DATA.img"
        else
            echo "  USRDATA  (preserved — not modified)"
        fi
        cat <<'EOF'

Protected partitions (PRELOADER, MBR, EBR1/2, NVRAM, LK, PROTECT_*, FAT, etc.) are NOT touched.
Have you already run '--inspect' to back up NVRAM/BOOTIMG/RECOVERY?
EOF
        if [ "${AUTO_YES}" -ne 1 ]; then
            printf "Type YES to begin flashing: "
            read -r REPLY
            if [ "${REPLY}" != "YES" ]; then
                echo "Aborted."
                exit 1
            fi
        fi

        FLASH_CMD="wo 0x1d80000 ${BOOT_LEN} ${PKG_DIR}/BOOTIMG.img;wo 0x2d80000 ${REC_LEN} ${PKG_DIR}/RECOVERY.img;wo 0x5180000 ${ROOT_LEN} ${PKG_DIR}/Y2ROOT.img"
        if [ "${WITH_DATA}" -eq 1 ]; then
            FLASH_CMD="${FLASH_CMD};wo 0x40380000 ${DATA_LEN} ${PKG_DIR}/Y2DATA.img"
        fi
        FLASH_CMD="${FLASH_CMD};reset"

        echo "==> Connect the powered-off Innioasis Y2 via USB now..."
        "${MTK_BIN}" ${MTK_PORT_ARGS[@]+"${MTK_PORT_ARGS[@]}"} multi "${FLASH_CMD}"

        cat <<'EOF'

==> Flash complete! Unplug USB and power on the Y2.
After first boot finishes setting up Internal Storage, plug USB back in and run:
  ./scripts/setup-y2-usb.sh --ssid "The Collective"
EOF
        ;;
esac
