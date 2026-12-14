#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
FW_IMG="${ROOT_DIR}/private/stock-3.2.0-fm/system.img"
IFACE=""
SSID=""
PSK_FILE=""
DELETE_PSK_FILE=0
COUNTRY="US"
SKIP_FIRMWARE=0

usage() {
    cat <<'EOF'
Usage: scripts/setup-y2-usb.sh [options]

Configure macOS USB Ethernet (10.42.0.2/24 -> 10.42.0.1), install MediaTek radio
firmware onto a booted Y2 over SSH, and optionally seed a WPA2 Wi-Fi network
without echoing passphrases or placing them on command lines.

Options:
  --iface <enX>       macOS USB Ethernet interface (auto-detects MAC 02:42:00:00:00:02)
  --ssid <name>       WPA2-PSK SSID to write to /data/network/wpa_supplicant.conf
  --psk-file <path>   Read passphrase from a mode-0600 file (prompts hidden if omitted)
  --delete-psk-file   Remove --psk-file after seeding Wi-Fi
  --country <CC>      Two-letter regulatory country code (default: US)
  --skip-firmware     Skip copying and installing private/stock-3.2.0-fm/system.img
  -h, --help          Show this help
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --iface) IFACE="${2:-}"; shift 2 ;;
        --ssid) SSID="${2:-}"; shift 2 ;;
        --psk-file) PSK_FILE="${2:-}"; shift 2 ;;
        --delete-psk-file) DELETE_PSK_FILE=1; shift ;;
        --country) COUNTRY="${2:-}"; shift 2 ;;
        --skip-firmware) SKIP_FIRMWARE=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) echo "ERROR: Unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

detect_y2_iface() {
    ifconfig | awk '
        /^[a-z0-9]+:/ { sub(/:$/, "", $1); cur=$1 }
        /ether 02:42:00:00:00:02/ { print cur; exit }
    '
}

detect_network_service() {
    local target_dev="$1"
    networksetup -listallhardwareports | awk -v dev="${target_dev}" '
        /^Hardware Port: / { port = substr($0, 16) }
        /^Device: / { if ($2 == dev) { print port; exit } }
    '
}

if [ -z "${IFACE}" ]; then
    IFACE="$(detect_y2_iface)"
fi

if [ -z "${IFACE}" ]; then
    echo "ERROR: Could not detect Y2 USB Ethernet interface (MAC 02:42:00:00:00:02)." >&2
    echo "Plug in a booted Y2 and try again, or pass --iface enX." >&2
    exit 1
fi

echo "==> Using USB Ethernet interface: ${IFACE}"
SERVICE="$(detect_network_service "${IFACE}" || true)"
NEEDS_IP_CONFIG=0
if ! ifconfig "${IFACE}" | grep -q 'inet 10\.42\.0\.2 '; then
    NEEDS_IP_CONFIG=1
elif [ -n "${SERVICE}" ] && networksetup -getinfo "${SERVICE}" | grep -q '^DHCP Configuration$'; then
    NEEDS_IP_CONFIG=1
fi

if [ "${NEEDS_IP_CONFIG}" -eq 1 ]; then
    if [ -n "${SERVICE}" ]; then
        echo "==> Configuring macOS Network Service \"${SERVICE}\" (${IFACE}) as Manual 10.42.0.2/24 (may prompt for sudo)..."
        sudo networksetup -setmanual "${SERVICE}" 10.42.0.2 255.255.255.0
        sudo ifconfig "${IFACE}" down && sudo ifconfig "${IFACE}" up
    else
        echo "==> Assigning 10.42.0.2/24 to ${IFACE} (may prompt for sudo)..."
        sudo ifconfig "${IFACE}" 10.42.0.2 netmask 255.255.255.0
    fi
fi

ssh-keygen -R 10.42.0.1 >/dev/null 2>&1 || true
SSH_OPTS=(-o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=accept-new)
echo "==> Checking SSH connectivity to root@10.42.0.1..."
if ! ssh "${SSH_OPTS[@]}" root@10.42.0.1 true; then
    echo "ERROR: SSH to root@10.42.0.1 failed. Ensure the Y2 finished booting." >&2
    exit 1
fi

if [ "${SKIP_FIRMWARE}" -eq 0 ]; then
    if [ ! -f "${FW_IMG}" ]; then
        echo "ERROR: Stock firmware image missing: ${FW_IMG}" >&2
        exit 1
    fi
    REMOTE_IMG="$(ssh "${SSH_OPTS[@]}" root@10.42.0.1 '
        if mountpoint -q /media/internal; then
            echo "/media/internal/.y2-system.img"
        elif mountpoint -q /media/sd; then
            echo "/media/sd/.y2-system.img"
        fi
    ')"
    if [ -z "${REMOTE_IMG}" ]; then
        echo "ERROR: Neither /media/internal nor /media/sd is mounted on the Y2 (system.img is 820 MB and cannot fit in RAM /tmp)." >&2
        echo "Restart the Y2 once so Internal Storage finishes mounting, then re-run this script." >&2
        exit 1
    fi
    echo "==> Copying ${FW_IMG} to ${REMOTE_IMG} and installing MediaTek radio firmware..."
    ssh "${SSH_OPTS[@]}" root@10.42.0.1 "cat > '${REMOTE_IMG}'" < "${FW_IMG}"
    ssh "${SSH_OPTS[@]}" root@10.42.0.1 "y2-platform firmware install '${REMOTE_IMG}' && rm -f '${REMOTE_IMG}' && y2-platform firmware status"
fi

if [ -n "${SSID}" ]; then
    if ! printf '%s' "${COUNTRY}" | grep -Eq '^[A-Z0-9]{2}$'; then
        echo "ERROR: --country must be a 2-character code (got: ${COUNTRY})" >&2
        exit 1
    fi

    PSK=""
    if [ -n "${PSK_FILE}" ]; then
        if [ ! -f "${PSK_FILE}" ]; then
            echo "ERROR: Passphrase file not found: ${PSK_FILE}" >&2
            exit 1
        fi
        python3 - "${PSK_FILE}" <<'PY'
import os, stat, sys
mode = stat.S_IMODE(os.stat(sys.argv[1]).st_mode)
if mode & 0o077:
    raise SystemExit(f"ERROR: {sys.argv[1]} must be readable by owner only (chmod 600), got {oct(mode)}")
PY
        PSK="$(tr -d '\r\n' < "${PSK_FILE}")"
    else
        IFS= read -rs -p "Wi-Fi passphrase for \"${SSID}\": " PSK
        printf '\n'
    fi

    if [ "${#PSK}" -lt 8 ] || [ "${#PSK}" -gt 63 ]; then
        unset PSK
        echo "ERROR: WPA2 passphrase must be 8-63 characters." >&2
        exit 1
    fi

    echo "==> Seeding WPA2 credentials for \"${SSID}\" on /data/network/wpa_supplicant.conf..."
    Y2_SSID="${SSID}" Y2_PSK="${PSK}" Y2_COUNTRY="${COUNTRY}" python3 - <<'PY' | \
        ssh "${SSH_OPTS[@]}" root@10.42.0.1 \
        "umask 077 && cat > /data/network/wpa_supplicant.conf && chmod 600 /data/network/wpa_supplicant.conf && printf '1\n' > /data/network/enabled && chmod 600 /data/network/enabled"
import hashlib, json, os

ssid = os.environ["Y2_SSID"]
psk = os.environ["Y2_PSK"]
country = os.environ["Y2_COUNTRY"]
raw_psk = hashlib.pbkdf2_hmac("sha1", psk.encode("utf-8"), ssid.encode("utf-8"), 4096, 32).hex()

lines = [
    "ctrl_interface=/run/wpa_supplicant",
    "update_config=1",
    f"country={country}",
    "",
    "network={",
    f"    ssid={json.dumps(ssid)}",
    f"    psk={raw_psk}",
    "    key_mgmt=WPA-PSK",
    "}",
]
print("\n".join(lines))
PY
    unset PSK
    if [ "${DELETE_PSK_FILE}" -eq 1 ] && [ -n "${PSK_FILE}" ]; then
        rm -f "${PSK_FILE}"
    fi

    echo "==> Reloading Wi-Fi configuration on Y2..."
    ssh "${SSH_OPTS[@]}" root@10.42.0.1 '
        if command -v wpa_cli >/dev/null 2>&1 && [ -S /run/wpa_supplicant/wlan0 ]; then
            wpa_cli -p /run/wpa_supplicant -i wlan0 reconfigure >/dev/null 2>&1 || true
        fi
        y2-platform firmware status || true
        echo "Note: if Wi-Fi was not enabled before firmware install, toggle Wi-Fi in Settings or reboot the Y2 once."
    '
fi

echo "==> USB setup complete."
