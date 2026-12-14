#!/usr/bin/env bash
set -euo pipefail

# Ensure named Docker volumes (initialized as root:root) are owned by builder.
for dir in \
    /home/builder/.cargo/registry \
    /work/y2-companion/target \
    /work/upstream/Y2Linux/.cache \
    /work/upstream/Y2Linux/out
do
    if [ -d "${dir}" ] && [ "$(stat -c '%u' "${dir}")" != "1000" ]; then
        chown -R builder:builder "${dir}"
    fi
done

export HOME=/home/builder
export USER=builder
export CARGO_HOME=/home/builder/.cargo
export RUSTUP_HOME=/home/builder/.rustup

if [ ! -f /home/builder/.gitignore_global ]; then
    printf '.DS_Store\n' > /home/builder/.gitignore_global
    chown builder:builder /home/builder/.gitignore_global
fi
if [ ! -f /home/builder/.gitconfig ]; then
    printf '[core]\n\texcludesFile = /home/builder/.gitignore_global\n' > /home/builder/.gitconfig
    chown builder:builder /home/builder/.gitconfig
fi

if [ "$#" -eq 0 ]; then
    set -- /bin/bash
fi

exec gosu builder "$@"
