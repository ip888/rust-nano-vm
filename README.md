# rust-nano-vm

> Sub-second cold-start and fork for enterprise Java workloads.
> KVM-based microVM snapshot/restore + MAP_PRIVATE fork-many.
> **Spring Petclinic warm restore on commodity hardware: safe fork
> (G4 entropy seal held, production path) `hv.restore()` in
> **~17 ms (p50)** / max 94 ms on `nanovm-jvm-bench`, 2048 MiB,
> 20 forks after 3 warmups. Lab unsafe-fast baseline (seal off) is
> 2.8 ms (p50) — same snapshot — kept honest for engine-level
> comparison only. A fresh boot of the same workload is ~67-71 s on
> the same class of host, so the warm restore shows the real win.
> ~0.7 MiB PSS per idle fork (`nanovm-fork-bench`, 128 MiB agent
> VM, 20 forks alive). Any JDK, any Linux + KVM host, independent
> of your database and your cloud.**
> ([measured benchmarks](BENCHMARKS.md) ·
> [Java quickstart](docs/java-cold-start-quickstart.md) ·
> [vs CRaC / SnapStart / Leyden / GraalVM](docs/java-vs-crac-snapstart-leyden.md))
>
> _Latest safe-fork numbers from a 2026-12-27 laptop run on `izula`
> (Intel Core i5-5250U @ 1.60 GHz, 4 CPUs, 7.7 GiB RAM, Linux
> 7.2.11-arch1-1) on main `5b62eab`. First measured fork after the
> snapshot still costs ~892 ms (JIT + de-mmap warmup), hence the 3
> warmup forks before the reported p50. First-HTTP-200 on the safe
> route is unmeasured until the bench gets a port-forward probe (it
> runs on vsock today). Reproduce on your own hardware before
> quoting anything publicly — see
> [BENCHMARKS.md §Caveats](BENCHMARKS.md)._

[![License: Apache-2.0 OR MIT](https://img.shields.io/badge/license-Apache--2.0_OR_MIT-blue.svg)](#license)
[![Rust](https://img.shields.io/badge/rust-1.94+-orange.svg)](rust-toolchain.toml)

## What it does

rust-nano-vm is a KVM (Kernel-based Virtual Machine — Linux's built-in
hypervisor) microVM engine that takes a snapshot of a **fully booted and
warmed** guest — kernel, userspace, JVM heap after warmup — and forks new
copies from it in milliseconds using MAP_PRIVATE copy-on-write memory.

The primitives are DB-agnostic and framework-agnostic. The current
enterprise product line targets **JVM cold-start**:

- **Spring Boot cold-start: 67 s → ~17 ms on the safe-fork
  path** — measured on Spring Petclinic (section 5 of
  BENCHMARKS.md, 2026-12-27). Snapshot a warmed
  ApplicationContext after JIT, fork on demand with the G4
  post-fork entropy seal held. The lab-only unsafe-fast mode is
  faster (~3 ms) but ships no entropy guarantee; the production
  path is the ~17 ms number.
- **CI integration-test boot: 10–60 s per test class → ~200 ms** — fork the
  warmed context per `@SpringBootTest` class.
- **Kubernetes HPA scale-out** (Horizontal Pod Autoscaler): sub-second
  ready pods instead of 30–60 s JVM warmup.
- **Multi-tenant JVM SaaS**: fork-per-tenant with warmed context, KVM
  isolation, ~10 MB and <200 ms per tenant.

No changes to your application code. Any JDK — OpenJDK, Corretto, Zulu,
Oracle. Your database wherever it lives — on-prem Oracle, AWS RDS,
Aurora, CloudSQL, Azure SQL, DynamoDB, Snowflake.

## How it compares

| Approach | Requires code changes | Requires build changes | Works with any JDK | Snapshots kernel + JVM |
|---|---|---|---|---|
| **CRaC** (Coordinated Restore at Checkpoint, JEP 462) | Yes (`Resource` hooks) | No | Only OpenJDK builds with CRaC | No (JVM only) |
| **AWS Lambda SnapStart** | No | No | Lambda-provided | Yes — but Lambda only |
| **GraalVM Native Image** | Yes (reflection metadata) | Yes (+10 min AOT compile) | GraalVM only | — (no snapshot; native binary) |
| **Spring AOT** (Spring 3+) | Minimal | Yes | Any | No |
| **rust-nano-vm** | **No** | **No** | **Any** | **Yes** |

## Measured performance

Reproducible on any Linux + KVM host; the numbers below are from an
Intel Broadwell @ 1.6 GHz laptop (2015-era hardware, 1 vCPU).
Modern Xeon / Ryzen will run faster — treat these as the floor.

### Spring Petclinic end-to-end (2026-11-16, first live JVM workload)

Real target workload: Spring Boot 3.x + JDK 21 + ZGC in a 2 GiB
guest. Fresh boot of the same workload takes 67 s on this host
(2.6 s kernel + 32 s Spring init to `:8080` + 30 s JIT warmup).
Warm-snapshot restore:

```
warm restore (20 forks after 3-fork warmup discard):
  min   2.38 ms
  p50   3.37 ms
  p95   3.60 ms
  p99   3.64 ms
  mean  2.99 ms
  failures: 0/20

time-to-ready speed-up (p50):  ~20 000×  (67 s → 3.37 ms)
```

Variance is tight — p99 is 8 % above p50. Cold snapshot restore
mean is 30.4 s on the current harness **because the cold snapshot
is captured pre-JIT**, so a fork from it has to redo the 30 s
warmup loop before the guest signals ready; the fork itself still
costs 2-7 ms. That measurement detail is documented and
scheduled to be refined in a follow-up.

### Tinyconfig microVM — cold boot vs restore (100 runs each, 2026-11-10)

```
cold boot latency:   min 380 ms   p50 381 ms   mean ~390 ms
restore latency:     min 2.3 ms   p50 2.6 ms   p99 3.9 ms   max 7.5 ms   mean 2.9 ms
speed-up (p50):      147.6×
```

The 100-run pass tightened restore p99 from 7.4 ms (10-sample
artifact) to 3.9 ms. Typical restore cost is 2–3 ms with occasional
~7 ms outliers from host scheduler jitter.

### 50 parallel forks from one snapshot

The characteristic workload: 50 microVMs restored concurrently from
one warm snapshot via `std::thread::spawn` + `MAP_PRIVATE` COW.

```
total wall-clock       :   472 ms   ← all 50 VMs ready
per-fork distribution  :   min 9.6 ms   p50 139 ms   p99 397 ms
theoretical sequential :  8094 ms   (50 × mean 162 ms)
speed-up (vs sequential)  17×

host memory per fork   :   172 KiB   (0.17 MiB)
total RSS delta        :     8.6 MiB for all 50 forks
```

Positioning: **Firecracker optimises 1→1 restore. rust-nano-vm
optimises 1→N parallel fork from the same warm snapshot.** On a
single-core host the parallelism is bounded by host CPU; on a 32-core
server the per-fork p99 spread shrinks dramatically.

Full methodology, caveats, and reproduction instructions:
**[BENCHMARKS.md](BENCHMARKS.md)**.

Rebuild the numbers yourself:

```sh
# Tinyconfig microVM: cold boot, restore, parallel fork-many.
NANOVM_INIT=agent tools/initramfs/build-initramfs.sh
cargo run -p bench --release --features kvm --bin nanovm-boot-bench -- \
    --mode both --runs 10
cargo run -p bench --release --features kvm --bin nanovm-parallel-fork-bench -- \
    --forks 50

# Production Spring Petclinic flow: build artifacts, boot through the
# KVM process fleet, snapshot a warmed VM, fork/restore, and verify
# real HTTP on every fork.
tools/java-demo/run.sh --forks 3
```

## Platform support

**Host OS:** Linux + KVM. Works on:

- Bare-metal Linux (RHEL, RHCOS, Ubuntu 22.04/24.04, Amazon Linux 2023)
- OpenShift / vanilla Kubernetes with `/dev/kvm` device access
- OpenShift Virtualization (KubeVirt) via `VirtualMachineInstance` CRD
- AWS EC2 metal instances (i3.metal, m5.metal, c5.metal, …)
- GCP nested-virt VMs (`--enable-nested-virtualization`)
- Azure Dsv5/Ev5 with nested virt
- OCI bare-metal

Not supported: macOS (no `/dev/kvm`), Windows (needs Hyper-V, out of scope).

**CPU architecture:** x86_64 with Intel VT-x (Intel Virtualization
Technology) or AMD-V/SVM (AMD Secure Virtual Machine) in v1. ARM64
(aarch64) planned for v2 once the x86_64 enterprise SKU has traction.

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
requiring Docker.

## Development

```sh
# Fast portable build — mock KVM backend, no /dev/kvm required.
cargo build --workspace
cargo test  --workspace

# Stable Java client for the same public REST contract.
(cd clients/java && mvn -B verify)
# Testcontainers driver (after publishing/installing the Java SDK locally).
(cd clients/java-testcontainers && mvn -B verify)

# Repeatable restart, worker-crash, artifact-failure, leak, and concurrency gate.
# Runs real-KVM fork/restore soak only when /dev/kvm is present.
bash scripts/soak-failure-gate.sh

# Real KVM backend — Linux + /dev/kvm required.
cargo build --features kvm -p nanovm-vmm-child
cargo test  --features kvm -p vm-kvm

# Bench (mock backend, CI-friendly).
cargo run --release -p bench --bin nanovm-fork-bench -- --forks 100
```

For one-node control-plane restart recovery, persistence configuration, and
the `recreated` / `expired` / `unrecoverable` decisions, see
[`docs/restart-recovery.md`](docs/restart-recovery.md).

The `kvm` feature stays opt-in so `cargo test --workspace` is green on
portable CI (no `/dev/kvm`, no root, no nested virt).

## Roadmap (public tier)

1. ✅ **Spring Petclinic proof-of-concept** — reference demo:
   snapshot a warmed Spring Boot app, fork ×20, each fork hits
   `NANOVM_PETCLINIC_READY` in 3 ms (p50). Done
   **2026-11-16**; see BENCHMARKS.md §4 and the
   `nanovm-jvm-bench` binary.
2. ✅ **Java SDK** — Java 17 REST client matching the published OpenAPI.
3. **Testcontainers-Java driver** — DB-agnostic integration that lets an
   existing JUnit suite fork a pre-warmed container image instead of
   booting one cold.
4. ✅ **Kubernetes operator** — `NanoVMSnapshot` + `NanoVMDeployment`
   CRDs, warm-pool intent, HPA. The operator now lives in the sibling
   repository [ip888/rust-nano-vm-k8s](https://github.com/ip888/rust-nano-vm-k8s)
   and tracks this engine via a pinned git dependency.
5. **JVM warm-snapshot recipes** — Spring Boot, Quarkus, Micronaut
   documented warmup procedures.
6. **CRaC integration** — optional, for shops already using CRaC hooks.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
