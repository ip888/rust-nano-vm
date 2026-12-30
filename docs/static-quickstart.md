# Warm a static Linux binary on KVM

Try a Go HTTP service or a Rust file worker. Both read a fixture once, snapshot a
live process and restore three copies in sequence. This developer preview is
for **trusted, self-contained Linux amd64 binaries**. Docker is optional for
a separate comparison. Use a dedicated, unprivileged account and nonsecret data.

## Build once

Start in a clean checkout on [Linux x86-64 with KVM](kvm-host.md).
Check read/write access to `/dev/kvm`, CPU virtualization, Linux memory PSI,
and an executable, disk-backed work directory with several GiB free. Keep the
path short for Unix sockets. The build uses one job at a time.

Install the repository Rust toolchain, Python 3.11+, Bash, curl, bsdtar,
coreutils, xz and the [kernel build dependencies](../tools/kernel/README.md).
Use a current Go compiler for the Go example. The following developer build
downloads sources, crates and a pinned Debian BusyBox package. The bundled
Firecracker sample kernel uses a different format.

```bash
set -eu
test -r /dev/kvm && test -w /dev/kvm
rustup target add x86_64-unknown-linux-musl
work=$(mktemp -d /var/tmp/n8.XXXXXXXX)
mkdir "$work/kernel"
cp tools/kernel/build-tiny-kernel.sh tools/kernel/*.fragment "$work/kernel/"
KERNEL_JOBS=1 KERNEL_PROFILE=oci "$work/kernel/build-tiny-kernel.sh"
tools/demo/build-static-runtime.sh "$work/runtime" "$work/kernel/cache/bzImage-oci"
```

## Run an example

In the same shell, run either command or both. The Rust demo does not require Go.
Use a fresh output directory each time.

```bash
tools/demo/static-demo.sh go "$work/runtime" "$work/go"
tools/demo/static-demo.sh rust "$work/runtime" "$work/rust"
```

Expect checksum and doctor output, one snapshot, three distinct fork IDs,
fresh random output and independent counters 1 and 2. The wrapper fails if
a check fails. Each guest has one vCPU and 192 MiB. The parent and each
child are deleted before starting the next child. Success ends with
`PASS static with cleanup`. The private process exits and leaves local logs,
build outputs and the packed archive under the new directory.

## Supply your own executable

Make a separate directory containing only the manifest, executable and
explicit nonsecret inputs. For example, the following is the complete
manifest for a service that listens on guest port 8080 and answers
`GET /` with 200. Name it `app.json`.

```json
{
  "binary": "service",
  "args": ["/data/fixture.txt"],
  "fixtures": ["fixture.txt"],
  "guest_port": 8080,
  "memory_mib": 192
}
```

The previous Go build created a matching directory and manifest. To pack
those inputs without booting, then run a freshly validated copy, use the
following commands. Substitute the absolute path to your own manifest as needed.

```bash
bin="$work/runtime/bin"
(cd "$bin" && sha256sum -c SHA256SUMS)
manifest="$work/go/input/go.json"
python3 -B tools/demo/binary.py pack "$manifest" "$work/pack" \
  --busybox "$bin/busybox" --agent "$bin/nanovm-agent"
python3 -B tools/demo/binary.py run "$manifest" "$work/custom" \
  --busybox "$bin/busybox" --agent "$bin/nanovm-agent" \
  --kernel "$bin/kernel" --bin-dir "$bin" --forks 3
```

- Build Go with `CGO_ENABLED=0 GOOS=linux GOARCH=amd64` or Rust with
  `--target x86_64-unknown-linux-musl -C relocation-model=static`. Only
  little-endian ELF64 ET_EXEC with an executable load segment and no
  dynamic segment or interpreter is accepted. Format checks cannot prove
  syscall compatibility, safety or the absence of runtime dependencies.
- Use a long-running process. It runs as UID 65534 in guest `/tmp` with
  an empty environment and literal arguments. Only simple sibling names
  are accepted. No links, recursive imports or input archives. Maximum
  executable size is 32 MiB. Up to 16 fixtures of 1 MiB each appear as
  read-only files in `/data`. Keep all inputs, arguments, logs and snapshots
  free of secrets. Treat the tools, runtime, kernel and local directories
  as trusted. Keep them private and unchanged throughout a run.
- Choose exactly one readiness signal. Set `guest_port` to 1024–65535 for
  HTTP via the authenticated loopback API. Bind the service to
  `169.254.0.2` in the guest. No host port is published for the service.
  Alternatively set both `"ready_file": "ready"` and `"fork_ack": true`, then create `/tmp/ready`.
  File mode leaves the external guest interface down. A ready file is
  inherited, so file mode requires a fresh post-fork acknowledgment.
  HTTP mode can opt into the same check with `"fork_ack": true`. The app must copy the new `/run/nanovm/fork_id` atomically into
  `/tmp/fork-ack` before serving work. Keep this file absent at snapshot.
- Memory defaults to 256 MiB, range 128–512. Use 1–8 sequential forks.
  `--timeout` sets the probe retry budget in seconds. In-flight API calls
  have separate timeouts. The examples are idle at capture. Go closes
  accepted connections and retains only its listening socket. The Rust
  worker waits for a new local job. Avoid in-flight writes, external
  connections, captured credentials and cached randomness. A hook alone
  cannot undo external effects. See the [compatibility matrix](workload-boundaries.md).
- Each run builds its own deterministic gzip/newc archive and pins kernel
  and archive hashes in a private v2 registry. The runner accepts no
  previously packed archive. It uses the existing fleet, agent and KVM worker.
  For custom programs it checks process, identity, readiness and any requested
  acknowledgment. Only the bundled demos check application data and entropy.

## Compare and clean up

```bash
tools/demo/static-demo.sh go "$work/runtime" "$work/go"
tools/demo/static-demo.sh rust "$work/runtime" "$work/paired" --compare
```

This runs one pair each at one and three cases with alternating order.
Each case includes readiness, two operations, memory sampling and teardown.
Warm setup includes the parent and snapshot. Common build, packing and
control plane startup are outside [the comparison](analyze.md). Only
successful verified pairs produce `run/trials.json`. The earliest tested
break-even applies only to that run.

For separate process and container controls run
`python3 -B tools/demo/static_baseline.py rust --docker` or replace `rust`
with `go`. This **executes the repository demo on the host**. Omit
`--docker` to skip the local Docker daemon entirely. The optional scratch
container uses no network beyond loopback, host mounts or published ports.
Both controls use stdio to drive the same fixture and two operations.
Go uses a local HTTP client. The resident container resets its counter
in place and shares the process. It cannot establish fresh VM isolation.
The application reports its own RSS and PSS. KVM samples include the Python
runner and its children. These scopes differ.

If a check fails, retain the output and inspect `run/server.log` privately.
For build failures check disk space, the compiler, kernel dependencies
and the pinned package availability. For readiness failures check the
guest address, UID, protocol and clock. Use fresh output paths for retries.
Wait for memory pressure to settle. Never widen KVM permissions or skip
a checksum to make this pass. If interrupted, confirm shutdown and empty
`ipc` and `snapshots` directories before deleting the trial. Once finished,
verify the generated path and remove only this session's files.

```bash
printf '%s\n' "$work"
case "$work" in /var/tmp/n8.????????) rm -r -- "$work" ;; esac
```

## Distribution

This is a local build. The kernel script verifies its pinned Linux archive.
The runtime script verifies [Debian's BusyBox package](https://packages.debian.org/trixie/amd64/busybox-static/download)
before extracting the single named binary and checking its digest. Generated
checksums detect local changes. They do not authenticate a third-party build.
Review [Linux licensing](https://www.kernel.org/doc/html/latest/process/license-rules.html),
[BusyBox GPLv2 and corresponding source](https://busybox.net/license.html),
the repository licenses and the terms of the application, dependencies and
fixtures before redistributing any image.
