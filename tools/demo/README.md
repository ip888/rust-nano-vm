# Warm Python catalogue through the fleet API

This Linux x86-64 developer preview uses a **trusted local image**. A
one-vCPU, 384 MiB Python service fills an in-memory SQLite catalogue. The
client starts a private, authenticated loopback control plane, captures
the warm VM, then creates two live copies through the metered fork API.
The control plane never needs a Docker socket.

## Run from the repository root

Use a KVM host with read/write access to `/dev/kvm`, the kernel build tools,
Rust with the musl target, Docker, Python 3.11+, gzip and bsdtar with newc
support. Use a short, fresh, disk-backed output directory. The recorder
requires Linux PSI and checks RAM and disk headroom before launch.
Leave room for all three guests and the uncompressed snapshot.

```sh
set -eu
KERNEL_PROFILE=jvm tools/kernel/build-tiny-kernel.sh
rustup target add x86_64-unknown-linux-musl
CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="-C relocation-model=static" \
  cargo build --release --locked -p guest-agent --target x86_64-unknown-linux-musl
cargo build --release --locked -p nanovm-jailer -p control-plane --bins
cargo build --release --locked -p nanovm-vmm-child --features kvm,virtio-net-smoltcp
docker pull --platform linux/amd64 busybox:1.37-musl
work=$(mktemp -d /var/tmp/nvm.XXXXXXXX)
docker build --platform linux/amd64 --iidfile "$work/id" tools/demo/apps/python
tools/demo/build-rootfs.sh "$(cat "$work/id")" \
  target/x86_64-unknown-linux-musl/release/nanovm-agent "$work/python.cpio.gz"
python3 tools/demo/smoke.py "$work/trial" python \
  --kernel tools/kernel/cache/bzImage-jvm --archive "$work/python.cpio.gz"
```

To reuse an image, pass its local ID to the packer and skip the Docker
build. Record the printed image IDs and hashes. Rebuilding a floating base
tag can change the resulting image. The packer exports stopped containers,
streams the root filesystem into newc and adds the static agent, BusyBox
and PID 1. It never extracts the image onto the host. It uses the image's
environment, working directory and exec arguments. The fixture
requires Alpine's nobody account. Only the guest bootstrap and agent
run as root. Volumes and alternate users are rejected. Do not put
credentials in the image. The resulting archive includes its environment.

For the Java client workflow, see [JUnit 5 on a private KVM fleet](junit.md).

## What the check proves

The generated version 2 registry pins both boot artifacts by SHA-256.
`POST /v1/vms` selects the template, then `POST /v1/vms/{id}/start`
boots it. This guest lacks a reliable real-time clock. PID 1 waits up to
45 seconds for the client to run `/nanovm/clock` via authenticated guest
exec. The client repeats that step on each restored guest **before its
own HTTP probes**. The process may run before this correction on restore.
Keep this server private. Applications requiring correct time at the first
resumed instruction need a stronger restore barrier.

The test probes `/v1/vms/{id}/ports/8080`, validates catalogue contents,
snapshots a known request count and forks twice. It requires distinct
agent fork IDs, fresh sample tokens, a live app PID, advancing or equal
guest uptime, and a sampled wall clock within two seconds of the host.
Independent mutations must leave the original and two copies with three
different counters. It verifies the REST inventory, deletes the snapshot
and VMs, shuts down the server and checks the socket and snapshot roots.

Inspect `trial/server.log` and `trial/templates.json` locally on failure.
The script retains them. A partial run or any failed check is a failure.
These results apply to the sample, with the project jailer and KVM worker.
No arbitrary image compatibility, production isolation or speedup is implied.

## Dependencies and distribution

No additional Cargo or Python packages are required. Project sources
are dual MIT/Apache-2.0. The locally assembled guest combines independently
licensed components, including Linux and BusyBox (GPLv2), the Python
runtime, Alpine packages and the application. This workflow builds locally
and publishes nothing. Review the precise image contents, notices and
source obligations before redistributing any guest artifacts.

## Node 22 reference

The Node catalogue builds a search index in memory. Use the same release
binaries and BusyBox image as above. Build the **oci** kernel profile for
this example. It adds the system calls used by the tested Alpine image
to the JVM configuration and has its own cache. The stock JVM kernel
failed during V8 startup on the Intel test host.

```sh
set -eu
KERNEL_PROFILE=oci tools/kernel/build-tiny-kernel.sh
work=$(mktemp -d /var/tmp/nvm.XXXXXXXX)
docker build --platform linux/amd64 --iidfile "$work/id" tools/demo/apps/node
tools/demo/build-rootfs.sh "$(cat "$work/id")" \
  target/x86_64-unknown-linux-musl/release/nanovm-agent "$work/node.cpio.gz"
python3 tools/demo/smoke.py "$work/trial" node \
  --kernel tools/kernel/cache/bzImage-oci --archive "$work/node.cpio.gz"
```

The Node trial uses 640 MiB per VM. It checks the same two live copies,
clock, non-root process and independent counters. Response tokens come
from the guest kernel after reseeding. Libraries with randomness cached
in userspace need separate restore hooks. This result covers the catalogue
only. The locally built Node image carries its own runtime and package licenses.

## Check snapshot deletion and guest file isolation

After preparing the Python image above, run this separate check on an
idle KVM host. It uses a fresh private server, one warm slot, the fleet
worker with timing diagnostics and two 384 MiB guests at peak.

```sh
timeout -k 25s 160s python3 -B tools/demo/recovery.py "$work/recovery" \
  --kernel tools/kernel/cache/bzImage-jvm --archive "$work/python.cpio.gz" \
  --server target/release/nanovm-control-plane \
  --worker target/release/nanovm-vmm-child --jailer target/release/nanovm-jailer
```

The seed writes a file in guest tmpfs, takes a snapshot, changes the file
and exits. A worker keeps the snapshot available without running the seed.
The first child changes its copy. The next request must use the prewarmed
worker and still read the original file after snapshot deletion. Both
guests must answer HTTP 200 with the inherited counter and distinct IDs.
The check requires empty inventories and worker directories at teardown.
It covers volatile guest storage only. Keep the pool disabled by default.
