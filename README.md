# NanoVM · Universal Workload Acceleration

**Our vision is a language-neutral way to reuse application startup work on your own hardware.**
NanoVM is an independent, open-source developer preview. Warm a supported workload
once, snapshot it and fork an isolated Linux microVM for each job. A lightweight
Rust engine uses KVM and copy-on-write guest memory.

## Choose your Quick Start

[Choose your platform](https://nanovm.app/#quick-start) or use a guide below.
Check the target OS and CPU. Stop if either differs from the archive.

| What you want to do | Download and run |
|---|---|
| Run real microVMs | [Linux x86-64 KVM runtime](#quick-start-from-the-linux-download). WSL, Docker or a Linux VM alone cannot guarantee KVM access. |
| Practice the lifecycle | [Portable demo for Windows, macOS or Linux on x64 and ARM64](docs/portable.md). In-memory simulation only. No application execution, VM isolation or acceleration claims. |

On **Windows or macOS**, choose the portable demo to practice locally.
For real guests, use an existing authorized connection to a Linux x86-64
KVM host and follow the Linux steps on that host. The experimental remote
client still needs independent two-host validation.

## Quick Start from the Linux download

Run the bundled Rust worker on your own machine. You need a **Linux x86-64**
host with glibc 2.34+ and libgcc, read/write access to `/dev/kvm`, Bash, curl, tar, sha256sum
and Python 3.11+ with lzma. Allow 2 GiB each of available RAM and disk.
Use a writable home directory that allows executables.
Use a regular user account. No compiler, Docker or checkout required.

This block downloads the [Linux x86-64 v0.0.4-rc2 prerelease](https://github.com/ip888/rust-nano-vm/releases/download/v0.0.4-rc2/rust-nano-vm-0.0.4-rc2-x86_64-unknown-linux-gnu.tar.gz), verifies the archive before extraction
and checks the files inside. Setup downloads and verifies a pinned Debian
BusyBox package for the guest. The sample runs locally.

```bash
(
  set -eu
  umask 077
  cd "$(mktemp -d "$HOME/nanovm.XXXXXXXX")"
  pkg=rust-nano-vm-0.0.4-rc2-x86_64-unknown-linux-gnu
  url=https://github.com/ip888/rust-nano-vm/releases/download/v0.0.4-rc2
  curl --proto '=https' --proto-redir '=https' -fLsS "$url/$pkg.tar.gz" -o bundle.tar.gz
  echo '4beddae9f9b4b9a737b038d5d4bcd77534baca3b2d778575753bbafc7c65d7b6  bundle.tar.gz' | sha256sum -c -
  tar xzf bundle.tar.gz
  cd "$pkg"
  pwd
  sha256sum --quiet --strict -c SHA256SUMS
  ./nanovm local doctor
  ./nanovm local setup
  ./nanovm local run
)
```

Look for **`"counter": 1`** and a final **`"cleaned": true`** in the JSON
output with exit code 0. The session removes the guest and snapshot. The
printed directory contains the reusable bundle. In that directory run
`./nanovm local run --workers 2` on a host with two available CPUs or
`./nanovm local session` to reuse a snapshot across batches.

[Bring a trusted static binary](docs/local.md#bring-a-trusted-application)
or check [troubleshooting](docs/local.md#troubleshooting),
[host requirements](docs/kvm-host.md), [compatibility](docs/workload-boundaries.md)
and the [release trial](docs/local-intel.md). Custom apps need an idle,
snapshot-safe state. The local CLI checks readiness. Verify your own results.

## Keep an app running in a development package

The [Linux download above](#quick-start-from-the-linux-download) still uses
`local`. The following commands require a trusted source-built package
with `local/managed.py`. They are unavailable in v0.0.4-rc2.
From the verified extraction, allow one pinned BusyBox download and run
the sample. This path needs at least 4 GiB of free swap. Use the same
directory to inspect or stop your guests.

```bash
./nanovm app setup --download
./nanovm app run sample
./nanovm app scale sample --instances 2
./nanovm app status
./nanovm app stop sample
```

The second guest reuses the first warm snapshot. Wait for **2 of 2 ready**.
If capacity is limited, check status and stop the remaining guest.
See [offline setup, trusted inputs and recovery](docs/local.md#keep-an-app-running).

## Binary first QuickStart from source

Start with a **trusted static Linux amd64 ET_EXEC** binary and nonsecret fixtures.
The Go HTTP service and Rust musl worker each check three sequential restores,
fresh identity, independent counters and cleanup. No Docker required for this path.

Follow the [local build steps](docs/static-quickstart.md#build-once) in a clean
checkout on Linux x86-64 with read/write access to `/dev/kvm`. You need the Rust
toolchain, Python 3.11+, kernel build dependencies, several GiB of free disk and
Go for the Go example. After building the kernel and runtime, use the same shell
and its `$work` directory. Choose either command with a fresh output path.

```bash
tools/demo/static-demo.sh go "$work/runtime" "$work/go"
tools/demo/static-demo.sh rust "$work/runtime" "$work/rust"
```

[Bring your own executable](docs/static-quickstart.md#supply-your-own-executable)
or try the separate [Java](docs/java-cold-start-quickstart.md),
[Python](tools/demo/README.md#run-from-the-repository-root) and
[Node.js](tools/demo/README.md#node-22-reference) examples.

## Try a batch or an invoice stage

With Go and the Rust musl target installed, reuse the source-build runtime above.
Use fresh paths and run one command at a time. Check memory and disk between runs.

```bash
python3 -B tools/demo/mixed.py warm "$work/mixed" --runtime "$work/runtime" --workers 1
tools/demo/invoice-demo.sh "$work/runtime" "$work/invoices" --jobs 6 --workers 1
```

The [default queue](docs/mixed-workloads.md) runs 25 Go quotes and 25 Rust
document totals. The [invoice demo](docs/invoice-stages.md) uses a deterministic
parser in place of an AI model. Six synthetic invoices used seven forks,
including one correction. The host checked the amounts and recorded each
result once in SQLite. No live inference or email was involved.

**50 jobs from four snapshots.** The [four-template queue](docs/mixed-workloads.md#add-the-two-catalogue-services)
requires two additional catalogue images and a matching Python kernel.
On an Intel i5-5250U, 20 Go, 20 Rust, five Python and five Node.js jobs
ran in 50 fresh forks, one guest at a time. The batch took **33.322 s**
including 25.619 s of setup. Fresh boots took **117.792 s** for the same
inputs. One run per method, including cleanup and excluding builds,
packaging and local input preparation. Native processes finished fastest
in separate Go and Rust trials. See the [Intel report, tested commits and raw timings](https://github.com/ip888/rust-nano-vm/blob/0fd33b56d8fa9e7b29269d80d4e7f0ad9bad464d/docs/mixed-intel-2026-12-30/README.md).

## What you can run from source

The download above is v0.0.4-rc2. Source changes do not update an existing
archive. Use a trusted checkout and check the prerequisites in each guide.

| Task | Start here |
|---|---|
| Check a trusted executable | [Candidate CLI and application digest](docs/local.md#verify-an-application-in-a-source-candidate) |
| Include runtime dependencies | [Pinned dynamic libraries](tools/demo/dynamic.md) or [a verified local OCI layout](tools/demo/local-oci.md) |
| Schedule bounded work | [Mixed jobs](docs/mixed-workloads.md) or [synthetic document stages](docs/execution.md) |
| Inspect one private trial | [Loopback Rust console](tools/private-console/README.md) |
| Evaluate snapshot cost | [Paired Go and Rust capture results](docs/capture-2026-12-31/README.md) |

See the [release checklist](docs/release-readiness.md) for evidence and remaining gates.

## Current status

See the [compatibility matrix](docs/workload-boundaries.md) for restore constraints.
[Linux ARM64 KVM](docs/workload-roadmap.md#p0--linux-arm64-kvm-active-core-runtime-priority)
is in active development and is not yet supported. Local OCI packaging is
experimental. General OCI images, dynamic executables, a web console and
AI orchestration remain outside the released Quick Start.

| Capability | Scope |
|---|---|
| KVM snapshot and copy-on-write restore | One vCPU per VM in the reference flow |
| Static Linux amd64 executables | Go HTTP service and Rust musl file worker with explicit nonsecret fixtures |
| Spring Petclinic | Oracle JDK 21, in-memory H2, one host |
| Java fork hook | The reference demo requires matching acknowledgments before serving traffic |
| REST API, Java SDK and Testcontainers | Portable client tests and an opt-in JUnit 5 catalogue example using the fleet API |
| Python and Node.js | Two trusted local Linux/amd64 catalogue images with separate kernel profiles |
| Outbound networking, persistent storage, distributed snapshots | Outside this acceptance test |
| Kubernetes operator | Separate development project |

## What it does

Boot and warm a guest application, take a snapshot, then restore copies. Engine restore is only one step: refresh entropy and identity, reconnect external resources, verify readiness, then serve traffic. Application-specific hooks may be needed for database pools, message brokers, credentials, clocks and scheduled tasks. There is no blanket no-code-change or all-JDK compatibility guarantee.

## How it compares

CRaC, AWS Lambda SnapStart, GraalVM Native Image and other microVM solutions address startup and warm-state reuse differently. NanoVM's research focus is a self-hosted, open application lifecycle that teams can adapt to their needs. Comparative superiority requires matched end-to-end measurements.

## Measuring performance

The [Intel KVM report](docs/static-intel-2026-12-30.md) records three sequential
restores per static example at [3e0748b](https://github.com/ip888/rust-nano-vm/commit/3e0748b45bbc833377da9fe3b513208aafc85334).
Internal restore excludes probes. Readiness and first work both start at the fork
request. The snapshot batch including warm setup and cleanup took longer than
fresh boot for one case and less time for three. Two was unmeasured. Native
processes started fastest for these tiny fixtures and share the host kernel.

Measure startup, snapshot creation, first restore and subsequent restores separately.
The [Intel acceptance record](docs/intel-kvm-acceptance.md) distinguishes a successful
Java hook acknowledgment, the readiness file and the first response from Petclinic.
[Historical benchmarks](BENCHMARKS.md) use different configurations and timing boundaries.

[Share a non-sensitive workload](https://github.com/ip888/rust-nano-vm/issues)
or contribute an adapter or integration test. See [nanovm.app](https://nanovm.app)
for the measured examples and [Java comparison](docs/java-vs-crac-snapstart-leyden.md)
for JVM-specific options.

## Build and test the workspace

```sh
cargo build --workspace --locked
cargo test --workspace
# JDK 17+ and Maven
(cd clients/java && mvn -B install)
(cd clients/java-testcontainers && mvn -B verify)
```

### Run a guest on Linux x86-64

Start with the [host checks](docs/kvm-host.md#quick-check). Allow space for
the kernel build, snapshot and all concurrent guests. A successful device
check alone cannot confirm that the application will boot.

| Goal | Start here | Check |
|---|---|---|
| Fork a static binary without Docker | [Go or Rust example](docs/static-quickstart.md) | Three sequential forks, inherited state, fresh entropy and independent outputs |
| Restore Spring Petclinic | [Java quickstart](docs/java-cold-start-quickstart.md) | Matching fork acknowledgment, readiness and application state |
| Fork a Python catalogue | [Python instructions](tools/demo/README.md#run-from-the-repository-root) | JVM kernel profile, 384 MiB per VM |
| Fork a Node.js catalogue | [Node 22 instructions](tools/demo/README.md#node-22-reference) | OCI kernel profile, 640 MiB per VM |
| Use a fresh guest in a Java test | [JUnit 5 example](tools/demo/junit.md) | Python catalogue guest, Java test client and cleanup |

The catalogue examples package trusted local images into guest archives.
They check HTTP responses, distinct identities and independent counters.
Use the [paired comparison](tools/demo/compare.md) to measure setup and
cleanup on your own host. Arbitrary OCI images remain outside this scope.

The KVM container image starts in mock mode. Its bundled Firecracker ELF
sample cannot boot with NanoVM's bzImage loader. Use the kernel and
archive in the selected guide for a real guest.

## Platform support

Read the [Go and Rust KVM observations](docs/static-intel-2026-12-30.md) for the measured scope.
See the [compatibility matrix and restore requirements](docs/workload-boundaries.md) before packaging a workload.

The real backend requires Linux x86_64 with VT-x or AMD-V/SVM and usable /dev/kvm. Native macOS, Windows and ARM64 virtualization are not supported by this release. Validate the actual KVM host; no cloud or JDK compatibility certification is implied.

## Repository layout

```
crates/
├── vm-core/            trait definitions (Hypervisor, Snapshot, …)
├── vm-mock/            in-memory backend for tests
├── vm-kvm/             real KVM backend (feature-gated: `--features kvm`)
├── snapshot/           snapshot manifest + memory backing format
├── virtio-fs/          virtio filesystem device
├── virtio-queue/       virtio queue primitives
├── virtio-vsock/       virtio-vsock host↔guest transport
├── vmm-ipc/            VMM ↔ host IPC framing
├── nanovm-vmm-child/   per-guest VMM child process
├── nanovm-jailer/      SUID-less jailer for the VMM child
├── nanovm-fleet/       fleet manager over multiple VMM children
├── guest-agent/        in-guest agent (warmup hooks, exec, health)
├── proto/              wire protocol shared by control-plane + guest
├── control-plane/      HTTP/REST API, multi-tenant ownership, warm pool
├── cli/                operator CLI
├── bench/              host-side snapshot/fork microbenchmark
└── api-bench/          HTTP-side fork-latency benchmark
```

The [clients/java](clients/java) module is the Java 17 REST client. The
[clients/java-testcontainers](clients/java-testcontainers) module provides a
`Startable` JUnit/Testcontainers driver that warms or forks snapshots without
requiring Docker for API integration. The [hardware example](tools/demo/junit.md)
uses Docker during image preparation.

## Development

```sh
# Fast portable build — mock KVM backend, no /dev/kvm required.
cargo build --workspace
cargo test  --workspace

# Stable Java client for the same public REST contract.
(cd clients/java && mvn -B install)
# Testcontainers driver (after publishing/installing the Java SDK locally).
(cd clients/java-testcontainers && mvn -B verify)

# Repeatable restart, worker-crash, artifact-failure, leak, and concurrency gate.
# Runs real-KVM fork/restore soak only when /dev/kvm is present.
bash scripts/soak-failure-gate.sh

# Real KVM backend — Linux + /dev/kvm required.
cargo build --features kvm -p nanovm-vmm-child
cargo test  --features kvm -p vm-kvm

# Hardware benchmarks: follow BENCHMARKS.md (KVM + guest artifacts required).
```

For one-node control-plane restart recovery, persistence configuration, and
the `recreated` / `expired` / `unrecoverable` decisions, see
[`docs/restart-recovery.md`](docs/restart-recovery.md).

The KVM feature is opt-in. A green portable CI build does not establish real-KVM acceptance; some hardware tests skip when device access or guest artifacts are unavailable.

## Roadmap

The [workload roadmap](docs/workload-roadmap.md) covers eight use cases,
their test plans and the remaining compatibility and isolation work.
Wider host coverage and private deployments still need validation.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
