#!/usr/bin/env bash
# Run on a clean Linux x86_64 builder with the pinned Rust target installed.
set -euo pipefail
umask 077
cd_root=$(cd "$(dirname "$0")/../.." && pwd)
tools="$cd_root/tools/arm64"
if (( $# > 1 )); then echo "usage: $0 [local-deb-directory]" >&2; exit 2; fi
work=$(mktemp -d)
work=$(realpath "$work")
echo "Private fixture workspace: $work"
if (( $# )); then
    cache=$(realpath -e "$1")
else
    cache=$work
    pool=https://deb.debian.org/debian/pool/main
    curl_args=(--proto '=https' --fail --silent --show-error --location --max-filesize 33554432 --max-time 180)
    curl "${curl_args[@]}" "$pool/l/linux-signed-arm64/linux-image-6.12.117+deb13-cloud-arm64_6.12.117-1_arm64.deb" -o "$cache/linux.deb"
    curl "${curl_args[@]}" "$pool/b/busybox/busybox-static_1.37.0-6+b9_arm64.deb" -o "$cache/busybox.deb"
fi
cd "$cd_root"
export CARGO_TARGET_DIR
CARGO_TARGET_DIR=$(realpath -m "${CARGO_TARGET_DIR:-target}")
bash "$tools/build-agent.sh"
agent="$CARGO_TARGET_DIR/aarch64-unknown-linux-musl/release/nanovm-agent"
python3 -IB "$tools/fixture.py" "$cache" "$agent" "$work/board"
cargo build --locked -p vm-kvm --example arm64_layout
layout="$CARGO_TARGET_DIR/debug/examples/arm64_layout"
python3 -B -m unittest discover -s "$tools"
cd "$work/board"
"$layout" >board.dts
dtc -I dts -O dtb -V 17 -o board.dtb board.dts
"$layout" | cmp - board.dts
python3 -IB "$tools/check_tree.py" .
grep '  board.dtb$' "$tools/SHA256SUMS" | sha256sum -c -

# Exercise only the device-free plan, including a modified DTB with valid length.
(cd "$cd_root" && cargo build --locked -p vm-kvm \
    --features arm64-prepare --example arm64_prepare)
prepare="$CARGO_TARGET_DIR/debug/examples/arm64_prepare"
"$prepare" "$work/board"
mkdir "$work/rejected"
ln Image initramfs.cpio "$work/rejected/"
cp board.dtb "$work/rejected/"
printf '\0' | dd of="$work/rejected/board.dtb" conv=notrunc status=none
if "$prepare" "$work/rejected" 2>"$work/rejection.log"; then
    echo 'accepted a modified board' >&2
    exit 1
fi
grep -F 'digest mismatch for board.dtb' "$work/rejection.log"
