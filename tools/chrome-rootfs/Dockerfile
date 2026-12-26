# syntax=docker/dockerfile:1.7
# Headless-Chromium sandbox rootfs for nanovm.
#
# Chromium's shared-library footprint pushes us off Alpine onto
# Debian 12 slim — the Alpine chromium package exists but ships
# without the usual X11 sandbox bits that headless Chromium uses
# under puppeteer / playwright / langchain's browser tools.

# See tools/node-rootfs/Dockerfile for the pinning policy.
ARG RUST_ALPINE=rust:1.82-alpine
ARG DEBIAN=debian:12-slim

# ---- stage 1: build the guest-agent (static musl, non-PIE) ----------
#
# Alpine's rust image is musl-native, so the x86_64-unknown-linux-musl
# target is the host target: no cross-compile toolchain to install,
# which also keeps the build identical to node/python rootfs images.
FROM ${RUST_ALPINE} AS agent-build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY . .
RUN RUSTFLAGS="-C relocation-model=static" \
    cargo build -p guest-agent --release --target x86_64-unknown-linux-musl \
 && strip target/x86_64-unknown-linux-musl/release/nanovm-agent

# ---- stage 2: Debian slim + Chromium --------------------------------
FROM ${DEBIAN} AS rootfs
# `chromium` (headless_shell + the wrapper) + minimum deps to render
# a page. `--no-install-recommends` + `rm -rf /var/lib/apt/lists/*`
# keep the layer under ~300 MiB.
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
        chromium \
        chromium-sandbox \
        ca-certificates \
        fonts-liberation \
        libasound2 \
        libnss3 \
        tini \
        iproute2 \
        mount \
        util-linux \
 && apt-get clean \
 && rm -rf /var/lib/apt/lists/* /var/cache/apt/archives/*

COPY --from=agent-build \
    /src/target/x86_64-unknown-linux-musl/release/nanovm-agent \
    /usr/sbin/nanovm-agent
COPY tools/chrome-rootfs/init.sh /sbin/nanovm-init
RUN rm -f /sbin/init /init \
 && mv /sbin/nanovm-init /sbin/init \
 && chmod +x /sbin/init \
 && ln -sf /sbin/init /init

WORKDIR /workspace
LABEL org.opencontainers.image.title="nanovm-headless-chrome-rootfs"
LABEL org.opencontainers.image.description="Headless Chromium sandbox rootfs for rust-nano-vm (template: headless-chrome)"
LABEL org.opencontainers.image.source="https://github.com/ip888/rust-nano-vm"
LABEL org.opencontainers.image.licenses="Apache-2.0 OR MIT"
