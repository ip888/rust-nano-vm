#!/usr/bin/env bash
# Explicit networked developer build. The separate pack and run commands
# never download anything or invoke a host compiler.
set -euo pipefail
umask 077
if (( EUID == 0 )) || [[ $# != 2 || "$1" != /* || "$2" != /* || ! -f "$2" ]]; then
    echo 'usage as an unprivileged user: build-static-runtime.sh /absolute/new/directory /trusted/bzImage-oci' >&2
    exit 2
fi
cd "$(dirname "$0")/../.."
mkdir -m 700 -- "$1"
work=$(realpath -- "$1")
export CARGO_TARGET_DIR="$work/target" CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=1 CARGO_PROFILE_DEV_DEBUG=0
mkdir "$work/bin"
# Verify the Debian package before extracting only the named regular file.
curl --proto '=https' --proto-redir '=https' --retry 2 --max-time 120 -fsSL \
    'https://deb.debian.org/debian/pool/main/b/busybox/busybox-static_1.37.0-6+b9_amd64.deb' -o "$work/busybox.deb"
(
    cd "$work"
    echo '598a3fd92bdafc34cd81196b2952ad36e910e47a4ecf162f8ce5e8e262598e53  busybox.deb' | sha256sum -c -
    bsdtar -xOf busybox.deb data.tar.xz | bsdtar -xOf - ./usr/bin/busybox >bin/busybox
    echo '7ae95c260622412ceba6eb9f45d68f616cdc091a1d71d6c0a08b5875bb2c31dd  bin/busybox' | sha256sum -c -
)
cp -- "$2" "$work/bin/kernel"
cargo build --locked -p cli -p control-plane -p nanovm-jailer --bins
cargo build --locked -p nanovm-vmm-child --features kvm,virtio-net-smoltcp
CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="-C relocation-model=static" \
    cargo build --locked --target x86_64-unknown-linux-musl -p guest-agent
cp "$work/target/debug/"{nanovm,nanovm-control-plane,nanovm-jailer,nanovm-vmm-child} "$work/bin/"
cp "$work/target/x86_64-unknown-linux-musl/debug/nanovm-agent" "$work/bin/"
(cd "$work/bin" && sha256sum busybox kernel nanovm* >SHA256SUMS && sha256sum -c SHA256SUMS)
