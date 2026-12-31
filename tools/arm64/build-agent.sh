#!/usr/bin/env bash
# Build the existing guest agent with no host-specific source paths in the ELF.
set -euo pipefail
cd "$(dirname "$0")/../.."
target=aarch64-unknown-linux-musl
cargo_home=${CARGO_HOME:-"$HOME/.cargo"}
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="\
${ARM_SYSROOT:+--sysroot=$ARM_SYSROOT }-C target-feature=+crt-static -C relocation-model=static -C strip=symbols \
--remap-path-prefix=$cargo_home/registry/src=/cargo --remap-path-prefix=$PWD=/nanovm"
cargo build --locked --release --target "$target" -p guest-agent --bin nanovm-agent
sha256sum "${CARGO_TARGET_DIR:-target}/$target/release/nanovm-agent"
