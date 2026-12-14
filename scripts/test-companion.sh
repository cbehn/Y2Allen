#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

"${ROOT_DIR}/scripts/dev-shell.sh" bash -euo pipefail -c '
cd /work/y2-companion

echo "==> Checking formatting (cargo fmt --check)"
cargo fmt --check

echo "==> Running clippy"
cargo clippy --all-targets -- -D warnings

echo "==> Running native unit tests"
cargo test --locked

echo "==> Cross-compiling ARMv7 release binary"
CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_LINKER=arm-linux-gnueabihf-gcc \
CC_armv7_unknown_linux_gnueabihf=arm-linux-gnueabihf-gcc \
AR_armv7_unknown_linux_gnueabihf=arm-linux-gnueabihf-ar \
CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_RUSTFLAGS="-C target-cpu=cortex-a7" \
cargo build --release --locked --offline --target armv7-unknown-linux-gnueabihf

BIN="/work/y2-companion/target/armv7-unknown-linux-gnueabihf/release/y2-companion"
echo "==> Verifying ARMv7 ELF architecture"
file "${BIN}" | grep -q "ARM, EABI5"

echo "==> Executing ARMv7 binary under qemu-arm"
qemu-arm -cpu cortex-a7 -L /usr/arm-linux-gnueabihf "${BIN}" --version
qemu-arm -cpu cortex-a7 -L /usr/arm-linux-gnueabihf "${BIN}" status

TMPDIR="$(mktemp -d)"
trap "rm -rf ${TMPDIR}" EXIT
ln -s "${BIN}" "${TMPDIR}/y2-gifts"
qemu-arm -cpu cortex-a7 -L /usr/arm-linux-gnueabihf -0 y2-gifts "${TMPDIR}/y2-gifts" test --date 2027-02-14 --dry-run
'
