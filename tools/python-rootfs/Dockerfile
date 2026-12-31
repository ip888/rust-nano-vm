# syntax=docker/dockerfile:1.7
# Python 3.12 sandbox rootfs for nanovm.
#
# Two-stage build (same shape as tools/node-rootfs/): stage 1 builds
# the Rust guest-agent as a static musl binary; stage 2 lays it on
# an Alpine Python 3.12 base. Running as a container is CI's smoke
# test; running as a microVM rootfs is the production shape.

# See tools/node-rootfs/Dockerfile for the pinning policy.
ARG RUST_ALPINE=rust:1.82-alpine
ARG PYTHON_ALPINE=python:3.12-alpine

FROM ${RUST_ALPINE} AS agent-build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY . .
RUN RUSTFLAGS="-C relocation-model=static" \
    cargo build -p guest-agent --release --target x86_64-unknown-linux-musl \
 && strip target/x86_64-unknown-linux-musl/release/nanovm-agent

FROM ${PYTHON_ALPINE} AS rootfs
RUN apk add --no-cache tini \
 && python3 -m ensurepip \
 && python3 -m pip install --no-cache-dir --upgrade pip

COPY --from=agent-build \
    /src/target/x86_64-unknown-linux-musl/release/nanovm-agent \
    /usr/sbin/nanovm-agent
COPY tools/python-rootfs/init.sh /sbin/nanovm-init
RUN rm -f /sbin/init /init \
 && mv /sbin/nanovm-init /sbin/init \
 && chmod +x /sbin/init \
 && ln -sf /sbin/init /init

WORKDIR /workspace
LABEL org.opencontainers.image.title="nanovm-python-312-rootfs"
LABEL org.opencontainers.image.description="Python 3.12 sandbox rootfs for rust-nano-vm (template: python-3-12)"
LABEL org.opencontainers.image.source="https://github.com/ip888/rust-nano-vm"
LABEL org.opencontainers.image.licenses="Apache-2.0 OR MIT"
