# syntax=docker/dockerfile:1.7
# Node 20 sandbox rootfs for nanovm.
#
# Two-stage build: the first stage builds the Rust guest-agent as a
# static musl binary; the second assembles a minimal Alpine userspace
# with Node 20 and the agent baked in.
#
# The output is intended to be flattened into an ext4 image by
# `build.sh`, not run as a container at runtime — but running it as a
# container is what CI uses to check that `node` works, with no KVM.
#
# Base images are pinned by digest so CI is reproducible and
# cosign-sign'able. To rotate, bump the ARG and re-pin.

# Base image references. On the first CI build each should be tightened
# from a plain tag to a `tag@sha256:…` pin — see README "Pins". The
# plain tag lets the first build run without a chicken-and-egg lookup.
ARG RUST_ALPINE=rust:1.82-alpine
ARG NODE_ALPINE=node:20-alpine

# ---- stage 1: build the guest-agent (static musl, non-PIE) ----------
FROM ${RUST_ALPINE} AS agent-build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY . .
# relocation-model=static forces ET_EXEC. The tinyconfig kernel we boot
# can't exec a static-PIE (ET_DYN) init, so keep this even though the
# agent runs as PID > 1 here; a future variant may run it as /init.
RUN RUSTFLAGS="-C relocation-model=static" \
    cargo build -p guest-agent --release --target x86_64-unknown-linux-musl \
 && strip target/x86_64-unknown-linux-musl/release/nanovm-agent

# ---- stage 2: minimal Node 20 Alpine rootfs --------------------------
FROM ${NODE_ALPINE} AS rootfs

# BusyBox + tini keep PID 1 well-behaved when run as a container,
# and the mknod/mount utilities init.sh uses are already in BusyBox.
RUN apk add --no-cache tini

COPY --from=agent-build \
    /src/target/x86_64-unknown-linux-musl/release/nanovm-agent \
    /usr/sbin/nanovm-agent

COPY tools/node-rootfs/init.sh /sbin/nanovm-init
RUN rm -f /sbin/init /init \
 && mv /sbin/nanovm-init /sbin/init \
 && chmod +x /sbin/init \
 && ln -sf /sbin/init /init

# Smoke-test inputs. These also make the image usable as `docker run
# --rm <image> node -e '…'` without an entrypoint.
WORKDIR /workspace
# No CMD — the image is a rootfs, not a service. CI invokes
# `docker run <image> node --version` directly.
LABEL org.opencontainers.image.title="nanovm-node-20-rootfs"
LABEL org.opencontainers.image.description="Node 20 sandbox rootfs for rust-nano-vm (template: node-20)"
LABEL org.opencontainers.image.source="https://github.com/ip888/rust-nano-vm"
LABEL org.opencontainers.image.licenses="Apache-2.0 OR MIT"
