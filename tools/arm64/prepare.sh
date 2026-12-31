#!/usr/bin/env bash
# Run on a qualified native host. The board already exists in a private directory.
set -euo pipefail
umask 077
if [[ $# != 2 || $1 != --native ]]; then
    echo 'usage: bash tools/arm64/prepare.sh --native /private/path/to/board' >&2
    exit 2
fi
board=$(realpath -e -- "$2")
cd "$(dirname "$0")/../.."
# Qualify this exact tree and check host access. Native topology is operator-attested.
bash tools/arm64/qualify.sh native
target=aarch64-unknown-linux-gnu
build=$(mktemp -d)
trap 'rm -rf -- "$build"' EXIT
cargo build --locked --target-dir "$build" --target "$target" \
    -p vm-kvm --features arm64-prepare --example arm64_prepare
exe="$build/$target/debug/examples/arm64_prepare"
sha256sum "$exe"
rc=0
timeout -k 5s 30s "$exe" "$board" --initialize || rc=$?
echo "setup_exit=$rc"
exit "$rc"
