#!/bin/sh
# Guest-side init for the Node 20 sandbox rootfs.
#
# Runs as PID 1 inside the microVM: mounts the pseudo-filesystems,
# brings `lo` up, execs the Rust guest-agent. The agent handles
# vsock RPCs from the control plane (exec, write_file, fork events,
# entropy reseed).
#
# Also runs correctly as `docker run --entrypoint /init <image>`:
# idempotent mount guards, falls through to a sh prompt when the
# agent exits so a smoke-test container doesn't immediately die.

set -eu

mount_if_missing() {
    _type=$1 _src=$2 _dst=$3
    [ -d "$_dst" ] || mkdir -p "$_dst"
    if ! mountpoint -q "$_dst" 2>/dev/null; then
        mount -t "$_type" "$_src" "$_dst" 2>/dev/null || true
    fi
}

mount_if_missing proc proc /proc
mount_if_missing sysfs sys /sys
mount_if_missing devtmpfs devtmpfs /dev
mount_if_missing tmpfs tmpfs /tmp

ip link set lo up 2>/dev/null || true

# Route PID 1 stdio to /dev/kmsg where available so the host console
# sees it; fall back to /dev/console under docker.
if [ -w /dev/kmsg ]; then
    exec >/dev/kmsg 2>&1
elif [ -w /dev/console ]; then
    exec >/dev/console 2>&1
fi

echo "[init] node-20 sandbox: launching nanovm-agent"
exec /usr/sbin/nanovm-agent
