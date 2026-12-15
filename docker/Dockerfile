FROM --platform=linux/amd64 ubuntu:24.04

ENV DEBIAN_FRONTEND=noninteractive

RUN apt-get update && apt-get install -y --no-install-recommends \
    android-sdk-libsparse-utils \
    bc \
    binutils \
    bison \
    bubblewrap \
    build-essential \
    bzip2 \
    ca-certificates \
    cpio \
    curl \
    diffutils \
    e2fsprogs \
    file \
    findutils \
    flex \
    gawk \
    gcc-arm-linux-gnueabihf \
    git \
    gosu \
    gzip \
    libc6-armhf-cross \
    libc6-dev-armhf-cross \
    libgcc-s1-armhf-cross \
    libsodium-dev \
    libsodium23 \
    libssl-dev \
    make \
    openssh-client \
    patch \
    perl \
    pkg-config \
    python3 \
    python3-pyelftools \
    python3-venv \
    qemu-user \
    rsync \
    tar \
    unzip \
    util-linux \
    wget \
    xz-utils \
    zlib1g-dev \
    zstd \
    && rm -rf /var/lib/apt/lists/*

RUN if id ubuntu >/dev/null 2>&1; then \
        usermod -l builder -d /home/builder -m ubuntu && \
        groupmod -n builder ubuntu; \
    else \
        groupadd -g 1000 builder && \
        useradd -m -u 1000 -g 1000 -s /bin/bash builder; \
    fi && \
    mkdir -p /work && chown builder:builder /work

USER builder
ENV HOME=/home/builder \
    CARGO_HOME=/home/builder/.cargo \
    RUSTUP_HOME=/home/builder/.rustup \
    PATH=/home/builder/.cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --no-modify-path --profile minimal --default-toolchain 1.99.0 && \
    rustup target add armv7-unknown-linux-gnueabihf && \
    rustup component add rustfmt clippy

USER root
RUN set -eux; \
    curl -fsSL https://ftp.gnu.org/gnu/make/make-4.4.1.tar.gz -o /tmp/make-4.4.1.tar.gz; \
    echo "dd16fb1d67bfab79a72f5e8390735c49e3e8e70b4945a15ab1f81ddb78658fb3  /tmp/make-4.4.1.tar.gz" | sha256sum -c -; \
    tar -xzf /tmp/make-4.4.1.tar.gz -C /tmp; \
    cd /tmp/make-4.4.1; \
    ./configure --prefix=/usr/local; \
    make -j"$(nproc)"; \
    make install; \
    rm -rf /tmp/make-4.4.1 /tmp/make-4.4.1.tar.gz

RUN apt-get update && apt-get install -y --no-install-recommends \
    libdbus-1-dev \
    libsqlite3-dev \
    libblkid-dev \
    libdrm-dev \
    libgbm-dev \
    libegl-dev \
    libgles-dev \
    libasound2-dev \
    libmount-dev \
    uuid-dev \
    && rm -rf /var/lib/apt/lists/*

COPY entrypoint.sh /usr/local/bin/y2-entrypoint.sh
RUN chmod 0755 /usr/local/bin/y2-entrypoint.sh

WORKDIR /work
ENTRYPOINT ["/usr/local/bin/y2-entrypoint.sh"]
CMD ["/bin/bash"]
