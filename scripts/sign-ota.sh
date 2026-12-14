#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
KEYS_DIR="${Y2_KEYS_DIR:-${HOME}/.config/y2allen/keys}"
KEY_FILE="${Y2_OTA_KEY_FILE:-ota-dev.key}"
KEY_ID="${Y2_OTA_KEY_ID:-y2allen-development-20261213}"
OUT_DIR="${1:-/work/artifacts/ota-test}"

if [ ! -f "${KEYS_DIR}/${KEY_FILE}" ]; then
    echo "ERROR: Signing key not found: ${KEYS_DIR}/${KEY_FILE}" >&2
    exit 1
fi

rm -rf "${ROOT_DIR}/artifacts/ota-test"

docker compose -f "${ROOT_DIR}/docker/docker-compose.yml" run --rm --no-TTY \
    -v "${KEYS_DIR}:/keys:ro" \
    y2-dev bash -euo pipefail -c '
KEY_PATH="/keys/'"${KEY_FILE}"'"
KEY_ID="'"${KEY_ID}"'"
OUT_DIR="'"${OUT_DIR}"'"
BASE="/work/artifacts/baseline"

SEQ="$(python3 -c "import json; print(json.load(open(\"${BASE}/versions.json\"))[\"update_sequence\"] + 1)")"
EXTRA_ARGS=()
if [ -f "${BASE}/RECOVERY.img" ]; then
    EXTRA_ARGS+=(--recovery "${BASE}/RECOVERY.img")
fi
if [[ "${KEY_ID}" == *development* ]]; then
    EXTRA_ARGS+=(--development-downgrade)
fi

rm -rf "${OUT_DIR}"
echo "==> Creating signed OTA bundle in ${OUT_DIR} (key_id=${KEY_ID}, sequence=${SEQ})"
python3 /work/upstream/Y2Linux/tools/update/package.py package \
    --image "${BASE}/Y2ROOT.img" \
    --bootimg "${BASE}/BOOTIMG.img" \
    --versions "${BASE}/versions.json" \
    --output "${OUT_DIR}" \
    --private "${KEY_PATH}" \
    --key-id "${KEY_ID}" \
    --sequence "${SEQ}" \
    --minimum-sequence 1 \
    --rollback-allowed \
    "${EXTRA_ARGS[@]}"

echo "==> Verifying signed OTA bundle with built ARMv7 y2-update-core (qemu-arm + bwrap)"
TARGET="/work/upstream/Y2Linux/out/y2-build/buildroot/target"
QEMU="/work/upstream/Y2Linux/.cache/environment/usr/bin/qemu-arm"
VERIFY_OUT="$(bwrap --unshare-all --uid 0 --gid 0 \
    --ro-bind "${TARGET}" / \
    --dev /dev --proc /proc \
    --tmpfs /data --tmpfs /run --tmpfs /tmp \
    --ro-bind "${OUT_DIR}" /tmp/ota \
    --ro-bind "${QEMU}" /run/qemu \
    -- sh -c "mkdir -m 0700 -p /data/updates /run/y2 && /run/qemu -cpu cortex-a7 /usr/sbin/y2-update-core check /tmp/ota")"
echo "${VERIFY_OUT}"

echo "==> Running negative tamper-rejection tests"
TMP_TAMPER="$(mktemp -d)"
trap "rm -rf ${TMP_TAMPER}" EXIT
cp -a "${OUT_DIR}/." "${TMP_TAMPER}/"
python3 -c "
from pathlib import Path
p = Path(\"${TMP_TAMPER}/manifest.json\")
raw = bytearray(p.read_bytes())
raw[10] ^= 0x01
p.write_bytes(bytes(raw))
"
if bwrap --unshare-all --uid 0 --gid 0 \
    --ro-bind "${TARGET}" / \
    --dev /dev --proc /proc \
    --tmpfs /data --tmpfs /run --tmpfs /tmp \
    --ro-bind "${TMP_TAMPER}" /tmp/ota \
    --ro-bind "${QEMU}" /run/qemu \
    -- sh -c "mkdir -m 0700 -p /data/updates /run/y2 && /run/qemu -cpu cortex-a7 /usr/sbin/y2-update-core check /tmp/ota" >/dev/null 2>&1; then
    echo "ERROR: tampered manifest.json was unexpectedly accepted!" >&2
    exit 1
fi
echo "Tampered manifest.json rejected as expected"

cp -f "${OUT_DIR}/manifest.json" "${TMP_TAMPER}/manifest.json"
python3 -c "
from pathlib import Path
p = Path(\"${TMP_TAMPER}/manifest.sig\")
raw = bytearray(p.read_bytes())
raw[0] ^= 0xff
p.write_bytes(bytes(raw))
"
if bwrap --unshare-all --uid 0 --gid 0 \
    --ro-bind "${TARGET}" / \
    --dev /dev --proc /proc \
    --tmpfs /data --tmpfs /run --tmpfs /tmp \
    --ro-bind "${TMP_TAMPER}" /tmp/ota \
    --ro-bind "${QEMU}" /run/qemu \
    -- sh -c "mkdir -m 0700 -p /data/updates /run/y2 && /run/qemu -cpu cortex-a7 /usr/sbin/y2-update-core check /tmp/ota" >/dev/null 2>&1; then
    echo "ERROR: corrupted manifest.sig was unexpectedly accepted!" >&2
    exit 1
fi
echo "Corrupted manifest.sig rejected as expected"
'
