#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
UPSTREAM_DIR="${ROOT_DIR}/upstream"
LOCK_FILE="${ROOT_DIR}/forks.lock.json"
BASELINE_TAG="${BASELINE_TAG:-baseline-322}"
GH_OWNER="${GH_OWNER:-cbehn}"

LOCKED=0
for arg in "$@"; do
    case "${arg}" in
        --locked) LOCKED=1 ;;
        -h|--help)
            echo "Usage: $0 [--locked]"
            exit 0
            ;;
        *)
            echo "Unknown argument: ${arg}" >&2
            exit 2
            ;;
    esac
done

mkdir -p "${UPSTREAM_DIR}"

read_lock_field() {
    local name="$1"
    local field="$2"
    python3 -c "import json, sys; print(json.load(open(sys.argv[1]))[sys.argv[2]][sys.argv[3]])" "${LOCK_FILE}" "${name}" "${field}"
}

setup_fork() {
    local name="$1"
    local target="${UPSTREAM_DIR}/${name}"
    local origin_url="https://github.com/${GH_OWNER}/${name}.git"
    local upstream_url="https://github.com/SchulzCode/${name}.git"
    local lock_branch="y2allen"
    local lock_commit=""

    if [ -f "${LOCK_FILE}" ]; then
        origin_url="https://github.com/$(read_lock_field "${name}" repo).git"
        lock_branch="$(read_lock_field "${name}" branch)"
        lock_commit="$(read_lock_field "${name}" commit)"
    fi

    if [ ! -d "${target}/.git" ]; then
        echo "==> Cloning ${origin_url} into ${target}"
        git clone "${origin_url}" "${target}"
    fi

    if ! git -C "${target}" remote get-url upstream >/dev/null 2>&1; then
        git -C "${target}" remote add upstream "${upstream_url}"
    fi

    echo "==> Fetching origin and upstream tags for ${name}"
    git -C "${target}" fetch origin --tags
    git -C "${target}" fetch upstream --tags

    if [ "${LOCKED}" -eq 1 ]; then
        if [ -z "${lock_commit}" ]; then
            echo "ERROR: ${LOCK_FILE} missing commit for ${name}" >&2
            exit 1
        fi
        echo "==> Checking out locked commit ${lock_commit} for ${name}"
        git -C "${target}" checkout --detach "${lock_commit}"
    elif git -C "${target}" show-ref --verify --quiet "refs/heads/${lock_branch}"; then
        git -C "${target}" checkout "${lock_branch}"
    elif git -C "${target}" show-ref --verify --quiet "refs/remotes/origin/${lock_branch}"; then
        git -C "${target}" checkout -b "${lock_branch}" "origin/${lock_branch}"
    else
        echo "==> Creating ${lock_branch} branch from ${BASELINE_TAG} in ${name}"
        git -C "${target}" checkout -b "${lock_branch}" "${BASELINE_TAG}"
    fi
}

setup_fork "Y2Linux"
setup_fork "Y2Reborn"

echo "==> Done. Fork checkouts ready:"
git -C "${UPSTREAM_DIR}/Y2Linux" log -1 --oneline
git -C "${UPSTREAM_DIR}/Y2Reborn" log -1 --oneline
