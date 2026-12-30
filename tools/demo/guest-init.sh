#!/nanovm/busybox sh
# PID 1 inside the demo microVM: mounts, network, nanovm-agent, then the
# container's own command (written to /nanovm/start by build-rootfs.sh).
BB=/nanovm/busybox
set -eu

$BB mkdir -p /dev /proc /sys /tmp /run
$BB mount -t devtmpfs none /dev
$BB mount -t proc none /proc
$BB mount -t sysfs none /sys
$BB mount -t tmpfs none /tmp
$BB mount -t tmpfs none /run
$BB mkdir -p /run/nanovm /dev/shm
$BB mount -t tmpfs none /dev/shm
exec </dev/null >/dev/kmsg 2>&1

# Docker supplies these at run time, so an exported image has them empty.
# Without them every lookup of the VM's own name waits for a DNS timeout.
$BB hostname nanovm
echo "127.0.0.1 localhost nanovm" >/etc/hosts
$BB ip link set lo up
if [ ! -e /nanovm/offline ]; then
    $BB ip addr add 169.254.0.2/24 dev eth0
    $BB ip link set eth0 up
fi

# The host refuses to fork a VM whose agent cannot reseed the kernel's
# random generator, so the agent has to be up before the snapshot.
NANOVM_AGENT_VSOCK=1024 /nanovm/agent >/run/nanovm/agent.log 2>&1 &
AGENT=$!
$BB sleep 1
if ! $BB kill -0 "$AGENT" 2>/dev/null; then
    echo "[demo] nanovm-agent died:"
    $BB cat /run/nanovm/agent.log
    exit 1
fi

# This kernel has no wall clock source. Do not launch the app with
# a bogus epoch. The client syncs via /nanovm/clock over vsock.
left=45
while [ ! -f /run/nanovm/clock-ready ]; do
    [ "$left" -gt 0 ] || { echo "[demo] clock deadline"; exit 1; }
    $BB sleep 1
    left=$((left - 1))
done
echo "[demo] starting the container command"
# Only PID 1 and the agent need guest root. Require the Alpine nobody UID.
[ "$($BB id -u nobody)" = 65534 ] || exit 1
$BB su -s /bin/sh -c 'exec /bin/sh /nanovm/start' nobody >/run/nanovm/app.log 2>&1 &
APP=$!
echo "$APP" >/run/nanovm/app.pid
status=0
wait "$APP" || status=$?
echo "[demo] the container command exited with status $status; last output:"
$BB tail -n 40 /run/nanovm/app.log
exit 1
