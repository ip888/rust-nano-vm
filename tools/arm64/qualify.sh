#!/usr/bin/env bash
# Explicit A1 preflight. Topology is operator-attested, never inferred from uname.
set -euo pipefail
if [[ $# != 1 || ! $1 =~ ^(native|nested)$ ]]; then
    echo "usage: $0 native|nested (authorized ARM64 Linux host only)" >&2
    exit 2
fi
cd "$(dirname "$0")/../.."
utc=$(date -u +%FT%TZ)
commit=$(git rev-parse --verify HEAD)
printf 'UTC=%s commit=%s operator_topology=%s\n' "$utc" "$commit" "$1"
uname -srm
if [[ $(uname -sm) != "Linux aarch64" || $EUID == 0 || ! -c /dev/kvm || ! -r /dev/kvm || ! -w /dev/kvm ]]; then
    echo 'BLOCKED. Requires unprivileged Linux ARM64 with existing KVM access.' >&2
    exit 1
fi
state=$(git status --porcelain)
if [[ -n $state ]]; then
    echo 'Use an isolated clean checkout so the recorded commit matches the probe.' >&2
    exit 1
fi
LC_ALL=C lscpu
page=$(getconf PAGESIZE)
[[ $page =~ ^[1-9][0-9]*$ ]]
printf 'host_page_bytes=%s\n' "$page"
rustc -Vv
build=$(mktemp -d)
trap 'rm -rf -- "$build"' EXIT
target=aarch64-unknown-linux-gnu
cargo build --locked --target-dir "$build" --target "$target" \
    -p vm-kvm --features arm64-probe --example arm64_probe
exe="$build/$target/debug/examples/arm64_probe"
sha256sum "$exe"
rc=0
timeout 30 "$exe" --probe --gicv3 || rc=$?
echo "probe_exit=$rc"
exit "$rc"
