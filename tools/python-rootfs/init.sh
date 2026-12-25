#!/bin/sh
# Guest-side init for the Python 3.12 sandbox rootfs. See
# tools/node-rootfs/init.sh for the per-step rationale — this file
# is intentionally a mirror so the three sandbox rootfs images share
# one boot shape.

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

if [ -w /dev/kmsg ]; then
    exec >/dev/kmsg 2>&1
elif [ -w /dev/console ]; then
    exec >/dev/console 2>&1
fi

echo "[init] python-3.12 sandbox: launching nanovm-agent"
exec /usr/sbin/nanovm-agent
