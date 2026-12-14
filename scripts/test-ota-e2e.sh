#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

"${ROOT_DIR}/scripts/dev-shell.sh" bash -euo pipefail -c '
TARGET="/work/upstream/Y2Linux/out/y2-build/buildroot/target"
QEMU="/work/upstream/Y2Linux/.cache/environment/usr/bin/qemu-arm"

if [ ! -x "${TARGET}/usr/sbin/y2-update-core" ]; then
    echo "ERROR: Built target rootfs missing. Run ./scripts/build-baseline.sh first." >&2
    exit 1
fi

WORK_TMP="$(mktemp -d)"
trap "rm -rf ${WORK_TMP}" EXIT

CHANNEL_FILE="${TARGET}/etc/y2linux/update-channel.json"
INDEX_URL="$(python3 -c "import json; print(json.load(open(\"${CHANNEL_FILE}\"))[\"index_url\"])")"
RELEASE_TMPL="$(python3 -c "import json; print(json.load(open(\"${CHANNEL_FILE}\"))[\"release_url\"])")"

echo "==> Channel index_url: ${INDEX_URL}"
curl -fsSL "${INDEX_URL}" -o "${WORK_TMP}/releases.json"
curl -fsSL "${INDEX_URL%.json}.sig" -o "${WORK_TMP}/releases.sig"

echo "==> Verifying live release index with ARMv7 y2-update-core check-index"
INDEX_OUT="$(bwrap --unshare-all --uid 0 --gid 0 \
    --ro-bind "${TARGET}" / \
    --dev /dev --proc /proc \
    --tmpfs /data --tmpfs /run --tmpfs /tmp \
    --ro-bind "${WORK_TMP}" /tmp/ota \
    --ro-bind "${QEMU}" /run/qemu \
    -- sh -c "mkdir -m 0700 -p /data/updates /run/y2 && /run/qemu -cpu cortex-a7 /usr/sbin/y2-update-core check-index /tmp/ota")"
echo "${INDEX_OUT}"

TAG="$(python3 -c "import json; print(json.loads(open(\"${WORK_TMP}/releases.json\").read())[\"latest\"][\"tag\"])")"
EXPECTED_MANIFEST_SHA="$(python3 -c "import json; print(json.loads(open(\"${WORK_TMP}/releases.json\").read())[\"latest\"][\"manifest_sha256\"])")"
MANIFEST_URL="${RELEASE_TMPL//\{tag\}/${TAG}}"
BASE_URL="${MANIFEST_URL%/manifest.json}"

echo "==> Fetching live release ${TAG} from ${BASE_URL}"
curl -fsSL "${BASE_URL}/manifest.json" -o "${WORK_TMP}/manifest.json"
curl -fsSL "${BASE_URL}/manifest.sig" -o "${WORK_TMP}/manifest.sig"

ACTUAL_MANIFEST_SHA="$(sha256sum "${WORK_TMP}/manifest.json" | awk "{print \$1}")"
if [ "${ACTUAL_MANIFEST_SHA}" != "${EXPECTED_MANIFEST_SHA}" ]; then
    echo "ERROR: manifest.json SHA-256 mismatch (${ACTUAL_MANIFEST_SHA} != ${EXPECTED_MANIFEST_SHA})" >&2
    exit 1
fi
echo "==> manifest.json SHA-256 matches signed release index: ${ACTUAL_MANIFEST_SHA}"

for asset in rootfs.ext4.gz bootimg.img.gz recovery.img.gz; do
    if python3 -c "import json, sys; m=json.load(open(\"${WORK_TMP}/manifest.json\")); sys.exit(0 if any(p[\"name\"]==\"${asset}\" for p in m[\"payloads\"].values()) else 1)"; then
        echo "==> Downloading ${asset}..."
        curl -fsSL "${BASE_URL}/${asset}" -o "${WORK_TMP}/${asset}"
    fi
done

echo "==> Verifying payloads and queueing update with ARMv7 y2-update-core (check + queue)"
bwrap --unshare-all --uid 0 --gid 0 \
    --ro-bind "${TARGET}" / \
    --dev /dev --proc /proc \
    --tmpfs /data --tmpfs /run --tmpfs /tmp \
    --ro-bind "${WORK_TMP}" /tmp/incoming \
    --ro-bind "${QEMU}" /run/qemu \
    -- sh -c "
        set -eu
        mkdir -m 0700 -p /data/updates /run/y2
        mkdir -m 0700 -p /data/updates/pending
        cp /tmp/incoming/* /data/updates/pending/
        /run/qemu -cpu cortex-a7 /usr/sbin/y2-update-core check /data/updates/pending >/dev/null
        echo \"y2-update-core check: PASS\"
        QUEUE_JSON=\$(/run/qemu -cpu cortex-a7 /usr/sbin/y2-update-core queue)
        echo \"y2-update-core queue: \${QUEUE_JSON}\"
        printf \"%s\" \"\${QUEUE_JSON}\" | grep -q \"\\\"state\\\":\\\"Queued\\\"\"
        /run/qemu -cpu cortex-a7 /usr/sbin/y2-update-core status | grep -q \"\\\"state\\\":\\\"Queued\\\"\"
    "

echo "==> Verifying gzip decompression and raw SHA-256 of downloaded payloads"
python3 - <<PY
import gzip, hashlib, json
from pathlib import Path

d = Path("${WORK_TMP}")
m = json.loads((d / "manifest.json").read_text())
for key, info in m["payloads"].items():
    p = d / info["name"]
    h = hashlib.sha256()
    total = 0
    with gzip.GzipFile(p, "rb") as gz:
        while chunk := gz.read(1024 * 1024):
            h.update(chunk)
            total += len(chunk)
    assert total == info["raw_bytes"], f"{key}: size mismatch {total} != {info[\"raw_bytes\"]}"
    assert h.hexdigest() == info["raw_sha256"], f"{key}: raw_sha256 mismatch"
    print(f"Verified {key} ({info[\"name\"]}): {total} bytes raw_sha256={h.hexdigest()[:12]}...")
PY

echo "==> Live Docker OTA E2E emulation PASSED (tag=${TAG})"
'
