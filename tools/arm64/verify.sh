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
"$prepare" "$work/board" --stage | grep -F 'Offline RAM readback passed.'
rc=0
"$prepare" "$work/board" --stage --initialize 2>"$work/conflict.log" || rc=$?
test "$rc" = 2
grep -F 'cannot be used with' "$work/conflict.log"

# Mutate private copies one at a time, leaving the authenticated board intact.
mkdir "$work/rejected"
cp Image initramfs.cpio board.dtb "$work/rejected/"
for blob in Image initramfs.cpio board.dtb; do
    python3 -IB - "$work/rejected/$blob" <<'PY'
import sys
with open(sys.argv[1], "r+b") as f:
    first = f.read(1)[0]
    f.seek(0)
    f.write(bytes([first ^ 1]))
PY
    if "$prepare" "$work/rejected" --stage 2>"$work/$blob.log"; then
        echo "accepted a modified $blob" >&2
        exit 1
    fi
    grep -F "digest mismatch for $blob" "$work/$blob.log"
    cp "$blob" "$work/rejected/"
done
grep -E '  (Image|initramfs\.cpio|board\.dtb)$' "$tools/SHA256SUMS" | sha256sum -c -
