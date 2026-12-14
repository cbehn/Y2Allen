#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
KEYS_DIR="${Y2_KEYS_DIR:-${HOME}/.config/y2allen/keys}"
REPO="cbehn/Y2Allen"
TAG=""
FROM_RUN=""
USE_DEV=0
SEQUENCE=""
MINIMUM_SEQUENCE="1"
NOTES=""
NOTES_FILE=""
PUBLISH=0
YES=0

usage() {
    cat <<'EOF'
Usage: scripts/publish-ota.sh --tag <tag> [options]

Package, locally Ed25519-sign, and verify a full Y2Allen OTA release bundle
(rootfs.ext4.gz, bootimg.img.gz, recovery.img.gz, manifest.json, manifest.sig,
releases.json, releases.sig, SHA256SUMS).

Options:
  --tag <tag>               Release tag (required, e.g. v0.1.0-alpha.1)
  --from-run <run-id>       Download unsigned candidate from GitHub Actions run ID
                            (defaults to local artifacts/baseline/)
  --dev                     Sign with ota-dev.key (y2allen-development-20261213)
                            instead of ota-release.key (y2allen-release-20261213)
  --sequence <int>          Override update sequence (default: versions.json + 1)
  --minimum-sequence <int>  Minimum compatible sequence (default: 1)
  --notes <text>            Release notes text (passed to manifest and GitHub Release)
  --notes-file <path>       Release notes markdown file for GitHub Release
  --repo <owner/name>       GitHub repository (default: cbehn/Y2Allen)
  --publish --yes           Publish signed release assets to GitHub Releases
  -h, --help                Show this help
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --tag) TAG="${2:-}"; shift 2 ;;
        --from-run) FROM_RUN="${2:-}"; shift 2 ;;
        --dev) USE_DEV=1; shift ;;
        --sequence) SEQUENCE="${2:-}"; shift 2 ;;
        --minimum-sequence) MINIMUM_SEQUENCE="${2:-}"; shift 2 ;;
        --notes) NOTES="${2:-}"; shift 2 ;;
        --notes-file) NOTES_FILE="${2:-}"; shift 2 ;;
        --repo) REPO="${2:-}"; shift 2 ;;
        --publish) PUBLISH=1; shift ;;
        --yes) YES=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

if [ -z "${TAG}" ]; then
    echo "ERROR: --tag is required" >&2
    usage >&2
    exit 2
fi

if ! printf '%s' "${TAG}" | grep -Eq '^[A-Za-z0-9_-][A-Za-z0-9._-]{0,63}$'; then
    echo "ERROR: Invalid release tag '${TAG}'" >&2
    exit 2
fi

if [ "${PUBLISH}" -eq 1 ] && [ "${YES}" -ne 1 ]; then
    echo "ERROR: --publish requires --yes confirmation" >&2
    exit 2
fi

if [ "${USE_DEV}" -eq 1 ]; then
    KEY_FILE="ota-dev.key"
    KEY_ID="y2allen-development-20261213"
else
    KEY_FILE="ota-release.key"
    KEY_ID="y2allen-release-20261213"
fi

if [ ! -f "${KEYS_DIR}/${KEY_FILE}" ]; then
    echo "ERROR: Signing key not found: ${KEYS_DIR}/${KEY_FILE}" >&2
    exit 1
fi

if [ -n "${FROM_RUN}" ]; then
    CANDIDATE_HOST="${ROOT_DIR}/artifacts/ci-run-${FROM_RUN}"
    rm -rf "${CANDIDATE_HOST}"
    mkdir -p "${CANDIDATE_HOST}"
    echo "==> Downloading candidate artifact from GitHub Actions run ${FROM_RUN} (${REPO})"
    gh run download "${FROM_RUN}" -R "${REPO}" -D "${CANDIDATE_HOST}"
    if [ ! -f "${CANDIDATE_HOST}/Y2ROOT.img" ]; then
        SUBDIR="$(find "${CANDIDATE_HOST}" -mindepth 1 -maxdepth 1 -type d | head -n 1)"
        if [ -n "${SUBDIR}" ] && [ -f "${SUBDIR}/Y2ROOT.img" ]; then
            mv "${SUBDIR}"/* "${CANDIDATE_HOST}/"
            rmdir "${SUBDIR}"
        fi
    fi
    if [ -f "${CANDIDATE_HOST}/SHA256SUMS" ]; then
        echo "==> Verifying downloaded candidate SHA256SUMS"
        (cd "${CANDIDATE_HOST}" && shasum -a 256 -c SHA256SUMS)
    fi
    CANDIDATE_CONT="/work/artifacts/ci-run-${FROM_RUN}"
else
    CANDIDATE_HOST="${ROOT_DIR}/artifacts/baseline"
    CANDIDATE_CONT="/work/artifacts/baseline"
fi

if [ ! -f "${CANDIDATE_HOST}/Y2ROOT.img" ] || [ ! -f "${CANDIDATE_HOST}/BOOTIMG.img" ] || [ ! -f "${CANDIDATE_HOST}/versions.json" ]; then
    echo "ERROR: Missing candidate files in ${CANDIDATE_HOST} (need Y2ROOT.img, BOOTIMG.img, versions.json)" >&2
    exit 1
fi

OUT_HOST="${ROOT_DIR}/artifacts/ota-${TAG}"
OUT_CONT="/work/artifacts/ota-${TAG}"
rm -rf "${OUT_HOST}"

TMP_HOST="$(mktemp -d)"
trap 'rm -rf "${TMP_HOST}"' EXIT

if command -v gh >/dev/null 2>&1; then
    echo "==> Checking existing release index on ${REPO}"
    gh release download --repo "${REPO}" -p releases.json -O "${TMP_HOST}/prev-releases.json" >/dev/null 2>&1 || true
fi

MANIFEST_NOTES="${NOTES}"
if [ -n "${NOTES_FILE}" ]; then
    if [ ! -f "${NOTES_FILE}" ]; then
        echo "ERROR: Notes file not found: ${NOTES_FILE}" >&2
        exit 1
    fi
    cp -f "${NOTES_FILE}" "${TMP_HOST}/release-notes.md"
    if [ -z "${MANIFEST_NOTES}" ]; then
        MANIFEST_NOTES="$(head -c 1800 "${NOTES_FILE}")"
    fi
fi

docker compose -f "${ROOT_DIR}/docker/docker-compose.yml" run --rm --no-TTY \
    -v "${KEYS_DIR}:/keys:ro" \
    -v "${TMP_HOST}:/ota-meta:ro" \
    y2-dev bash -euo pipefail -c '
BASE="'"${CANDIDATE_CONT}"'"
OUT_DIR="'"${OUT_CONT}"'"
KEY_PATH="/keys/'"${KEY_FILE}"'"
KEY_ID="'"${KEY_ID}"'"
TAG="'"${TAG}"'"
SEQ_OVERRIDE="'"${SEQUENCE}"'"
MIN_SEQ="'"${MINIMUM_SEQUENCE}"'"
NOTES="'"${MANIFEST_NOTES}"'"

if [ -n "${SEQ_OVERRIDE}" ]; then
    SEQ="${SEQ_OVERRIDE}"
else
    SEQ="$(python3 -c "import json; print(json.load(open(\"${BASE}/versions.json\"))[\"update_sequence\"] + 1)")"
fi

EXTRA_ARGS=()
if [ -f "${BASE}/RECOVERY.img" ]; then
    EXTRA_ARGS+=(--recovery "${BASE}/RECOVERY.img")
fi
if [[ "${KEY_ID}" == *development* ]]; then
    EXTRA_ARGS+=(--development-downgrade)
fi

rm -rf "${OUT_DIR}"
echo "==> Signing OTA package (tag=${TAG}, key_id=${KEY_ID}, sequence=${SEQ})"
python3 /work/upstream/Y2Linux/tools/update/package.py package \
    --image "${BASE}/Y2ROOT.img" \
    --bootimg "${BASE}/BOOTIMG.img" \
    --versions "${BASE}/versions.json" \
    --output "${OUT_DIR}" \
    --private "${KEY_PATH}" \
    --key-id "${KEY_ID}" \
    --sequence "${SEQ}" \
    --minimum-sequence "${MIN_SEQ}" \
    --rollback-allowed \
    --notes "${NOTES}" \
    "${EXTRA_ARGS[@]}" >/dev/null

echo "==> Generating signed release index (releases.json + releases.sig)"
python3 - <<PY
import json, sys, time
from pathlib import Path

sys.path.insert(0, "/work/upstream/Y2Linux")
from tools.update import package

out_dir = Path("${OUT_DIR}")
prev_path = Path("/ota-meta/prev-releases.json")
prev = json.loads(prev_path.read_text()) if prev_path.is_file() else None
serial = int(time.time())
if prev and prev.get("serial", 0) >= serial:
    serial = prev["serial"] + 1
withdrawn = (prev or {}).get("withdrawn", [])
latest = package.index_entry("${TAG}", (out_dir / "manifest.json").read_bytes())
index = package.release_index(out_dir, latest, Path("${KEY_PATH}"), "${KEY_ID}", serial, withdrawn)
print(json.dumps(index, indent=2))
PY

(cd "${OUT_DIR}" && sha256sum rootfs.ext4.gz bootimg.img.gz manifest.json manifest.sig releases.json releases.sig $([ -f recovery.img.gz ] && echo recovery.img.gz) > SHA256SUMS)

TARGET="/work/upstream/Y2Linux/out/y2-build/buildroot/target"
QEMU="/work/upstream/Y2Linux/.cache/environment/usr/bin/qemu-arm"
if [ -x "${TARGET}/usr/sbin/y2-update-core" ] && [ -x "${QEMU}" ]; then
    echo "==> Verifying manifest and release index with ARMv7 y2-update-core (qemu-arm + bwrap)"
    run_core() {
        local dir="$1"
        shift
        bwrap --unshare-all --uid 0 --gid 0 \
            --ro-bind "${TARGET}" / \
            --dev /dev --proc /proc \
            --tmpfs /data --tmpfs /run --tmpfs /tmp \
            --ro-bind "${dir}" /tmp/ota \
            --ro-bind "${QEMU}" /run/qemu \
            -- sh -c "mkdir -m 0700 -p /data/updates /run/y2 && /run/qemu -cpu cortex-a7 /usr/sbin/y2-update-core $* /tmp/ota"
    }

    run_core "${OUT_DIR}" check >/dev/null
    echo "y2-update-core check: PASS"
    run_core "${OUT_DIR}" check-index >/dev/null
    echo "y2-update-core check-index: PASS"

    TMP_TAMPER="$(mktemp -d)"
    trap "rm -rf ${TMP_TAMPER}" EXIT
    cp -a "${OUT_DIR}/." "${TMP_TAMPER}/"

    python3 -c "from pathlib import Path; p=Path(\"${TMP_TAMPER}/manifest.json\"); b=bytearray(p.read_bytes()); b[10]^=1; p.write_bytes(bytes(b))"
    if run_core "${TMP_TAMPER}" check >/dev/null 2>&1; then
        echo "ERROR: tampered manifest.json was unexpectedly accepted!" >&2
        exit 1
    fi
    echo "Tampered manifest.json rejected as expected"

    cp -f "${OUT_DIR}/manifest.json" "${TMP_TAMPER}/manifest.json"
    python3 -c "from pathlib import Path; p=Path(\"${TMP_TAMPER}/manifest.sig\"); b=bytearray(p.read_bytes()); b[0]^=0xff; p.write_bytes(bytes(b))"
    if run_core "${TMP_TAMPER}" check >/dev/null 2>&1; then
        echo "ERROR: corrupted manifest.sig was unexpectedly accepted!" >&2
        exit 1
    fi
    echo "Corrupted manifest.sig rejected as expected"

    cp -f "${OUT_DIR}/manifest.sig" "${TMP_TAMPER}/manifest.sig"
    python3 -c "from pathlib import Path; p=Path(\"${TMP_TAMPER}/releases.json\"); b=bytearray(p.read_bytes()); b[10]^=1; p.write_bytes(bytes(b))"
    if run_core "${TMP_TAMPER}" check-index >/dev/null 2>&1; then
        echo "ERROR: tampered releases.json was unexpectedly accepted!" >&2
        exit 1
    fi
    echo "Tampered releases.json rejected as expected"
else
    echo "NOTE: Local Buildroot target not present; skipping ARMv7 y2-update-core check."
fi
'

ls -lh "${OUT_HOST}"

if [ "${PUBLISH}" -eq 1 ]; then
    if [ ! -f "${TMP_HOST}/release-notes.md" ]; then
        cat > "${TMP_HOST}/release-notes.md" <<EOF
Y2Allen OTA release \`${TAG}\` (${KEY_ID}).

${MANIFEST_NOTES}
EOF
    fi
    echo "==> Publishing signed OTA release ${TAG} to ${REPO}"
    gh release create "${TAG}" "${OUT_HOST}"/* \
        --repo "${REPO}" \
        --title "Y2Allen ${TAG}" \
        --notes-file "${TMP_HOST}/release-notes.md"
else
    echo "==> Dry-run complete (nothing uploaded to GitHub)."
    echo "    To publish this signed release, re-run with: --publish --yes"
fi
