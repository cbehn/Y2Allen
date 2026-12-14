#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PUB_KEY="${Y2_SSH_PUBKEY:-${HOME}/.ssh/id_ed25519.pub}"
FROM_RUN=""
OUT_HOST="${ROOT_DIR}/artifacts/first-install"

usage() {
    cat <<'EOF'
Usage: scripts/package-first-install.sh [options]

Build a ready-to-flash first-install package under artifacts/first-install/
containing BOOTIMG.img, RECOVERY.img, Y2ROOT.img, Y2DATA.img (pre-seeded with
your SSH public key for root@10.42.0.1 over USB), scatter files, and SHA256SUMS.

Options:
  --from-run <run-id>     Download candidate from a GitHub Actions run ID
                          (defaults to local artifacts/baseline/)
  --public-key <path>     SSH public key to seed into Y2DATA.img
                          (default: ~/.ssh/id_ed25519.pub)
  --output <dir>          Output directory (default: artifacts/first-install)
  -h, --help              Show this help
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --from-run) FROM_RUN="${2:-}"; shift 2 ;;
        --public-key) PUB_KEY="${2:-}"; shift 2 ;;
        --output) OUT_HOST="${2:-}"; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

if [ ! -f "${PUB_KEY}" ]; then
    echo "ERROR: SSH public key not found: ${PUB_KEY}" >&2
    exit 1
fi

if [ -n "${FROM_RUN}" ]; then
    CANDIDATE_HOST="${ROOT_DIR}/artifacts/ci-run-${FROM_RUN}"
    rm -rf "${CANDIDATE_HOST}"
    mkdir -p "${CANDIDATE_HOST}"
    echo "==> Downloading candidate artifact from GitHub Actions run ${FROM_RUN}"
    gh run download "${FROM_RUN}" -R cbehn/Y2Allen -D "${CANDIDATE_HOST}"
    if [ ! -f "${CANDIDATE_HOST}/Y2ROOT.img" ]; then
        SUBDIR="$(find "${CANDIDATE_HOST}" -mindepth 1 -maxdepth 1 -type d | head -n 1)"
        if [ -n "${SUBDIR}" ] && [ -f "${SUBDIR}/Y2ROOT.img" ]; then
            mv "${SUBDIR}"/* "${CANDIDATE_HOST}/"
            rmdir "${SUBDIR}"
        fi
    fi
    if [ -f "${CANDIDATE_HOST}/SHA256SUMS" ]; then
        (cd "${CANDIDATE_HOST}" && shasum -a 256 -c SHA256SUMS)
    fi
    CANDIDATE_CONT="/work/artifacts/ci-run-${FROM_RUN}"
else
    CANDIDATE_HOST="${ROOT_DIR}/artifacts/baseline"
    CANDIDATE_CONT="/work/artifacts/baseline"
fi

for req in BOOTIMG.img RECOVERY.img Y2ROOT.img versions.json; do
    if [ ! -f "${CANDIDATE_HOST}/${req}" ]; then
        echo "ERROR: Missing ${req} in ${CANDIDATE_HOST}" >&2
        exit 1
    fi
done

REL_OUT="${OUT_HOST#"${ROOT_DIR}/"}"
if [ "${REL_OUT}" = "${OUT_HOST}" ]; then
    echo "ERROR: --output must be inside ${ROOT_DIR}" >&2
    exit 1
fi
OUT_CONT="/work/${REL_OUT}"
rm -rf "${OUT_HOST}"
mkdir -p "${OUT_HOST}"

TMP_KEY_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_KEY_DIR}"' EXIT
cp -f "${PUB_KEY}" "${TMP_KEY_DIR}/owner.pub"
chmod 0644 "${TMP_KEY_DIR}/owner.pub"

docker compose -f "${ROOT_DIR}/docker/docker-compose.yml" run --rm --no-TTY \
    -v "${TMP_KEY_DIR}:/ssh-pub:ro" \
    y2-dev bash -euo pipefail -c '
CANDIDATE="'"${CANDIDATE_CONT}"'"
OUT="'"${OUT_CONT}"'"

cp -f "${CANDIDATE}/BOOTIMG.img" "${OUT}/BOOTIMG.img"
cp -f "${CANDIDATE}/RECOVERY.img" "${OUT}/RECOVERY.img"
cp -f "${CANDIDATE}/Y2ROOT.img" "${OUT}/Y2ROOT.img"
cp -f "${CANDIDATE}/versions.json" "${OUT}/versions.json"

python3 - <<PY
import sys
from pathlib import Path

sys.path.insert(0, "/work/upstream/Y2Linux")
from tools.production import first_owner, layout, owner_data

out = Path("${OUT}")
pub = Path("/ssh-pub/owner.pub")
key_bytes = owner_data.public_key(pub)
data_img = out / "Y2DATA.img"
first_owner.make_seed(data_img, key_bytes)

stock_scatter = Path("/work/upstream/Y2Linux/tests/fixtures/production/MT6582_Android_scatter.txt").read_text()
(out / "MT6582_Android_scatter.txt").write_text(layout.make_public_scatter(stock_scatter))
(out / "MT6582_preserve_data_scatter.txt").write_text(layout.make_scatter(stock_scatter, False))
(out / "owner-authorized.pub").write_bytes(key_bytes)
PY

(cd "${OUT}" && sha256sum BOOTIMG.img RECOVERY.img Y2ROOT.img Y2DATA.img MT6582_Android_scatter.txt MT6582_preserve_data_scatter.txt versions.json owner-authorized.pub > SHA256SUMS)
ls -lh "${OUT}"
'

echo "==> First-install package ready in ${OUT_HOST}"
