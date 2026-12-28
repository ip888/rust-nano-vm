# rust-nano-vm

**NanoVM — open-source application snapshot and execution runtime (developer preview).**

NanoVM explores how to initialize an application once, capture its warmed state in a Linux/KVM microVM, and restore independent copies on infrastructure developers control. The engine uses Rust, KVM and copy-on-write guest memory.

The first evaluation focus is Java integration testing and CI: measure whether reusing initialized application state reduces setup time without compromising test isolation or correctness. Self-hosted AI environments and production scale-out are additional research directions, not released product guarantees.

[Java quickstart](docs/java-cold-start-quickstart.md) · [Benchmarks](BENCHMARKS.md) · [Java technology comparison](docs/java-vs-crac-snapstart-leyden.md)

## Current status

[See the Intel KVM acceptance record](docs/intel-kvm-acceptance.md) for the exact integration commit, commands, timings, test scope and remaining limitations. Run the [Java quickstart](docs/java-cold-start-quickstart.md) on Linux x86_64 with KVM.

| Capability | Scope |
|---|---|
| KVM snapshot and copy-on-write restore | One vCPU per VM in the reference flow |
| Spring Petclinic | Oracle JDK 21, in-memory H2, one host |
| Java fork hook | The reference demo requires matching acknowledgments before serving traffic |
| REST API, Java SDK and Testcontainers | Portable tests cover the clients. The fleet demo runs directly against ProcessFleet |
| Generic OCI images, Python and Node.js | Development experiments |
| Outbound networking, persistent storage, distributed snapshots | Outside this acceptance test |
| Kubernetes operator | Separate development project |

## What it does

Boot and warm a guest application, take a snapshot, then restore copies. Engine restore is only one step: refresh entropy and identity, reconnect external resources, verify readiness, then serve traffic. Application-specific hooks may be needed for database pools, message brokers, credentials, clocks and scheduled tasks. There is no blanket no-code-change or all-JDK compatibility guarantee.

## How it compares

CRaC, AWS Lambda SnapStart, GraalVM Native Image and other microVM solutions address startup and warm-state reuse differently. NanoVM's research focus is a self-hosted, open application lifecycle that teams can adapt to their needs. Comparative superiority requires matched end-to-end measurements.

## Measuring performance

Measure startup, snapshot creation, first restore and subsequent restores separately.
The [Intel acceptance record](docs/intel-kvm-acceptance.md) distinguishes a successful
Java hook acknowledgment, the readiness file and the first response from Petclinic.
[Historical benchmarks](BENCHMARKS.md) use different configurations and timing boundaries.

## Start here

```sh
cargo build --workspace --locked
cargo test --workspace
# JDK 17+ and Maven
(cd clients/java && mvn -B install)
(cd clients/java-testcontainers && mvn -B verify)
```

For the real-KVM reference demo, follow the [Java quickstart](docs/java-cold-start-quickstart.md). Mock tests do not boot guests.

## Platform support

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
requiring Docker for API integration; real-KVM acceptance is pending.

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

1. Integrate the generic application demo and application-aware restore lifecycle into the supported API.
2. Publish a verified clean-host quickstart, preflight checks and simpler distribution of kernels, agents and binaries.
3. Validate Java integration testing (JUnit/Testcontainers) on real KVM, against optimized conventional test setups.
4. Add validated Python and Node.js examples; measure application readiness, first HTTP response and break-even points.
5. Establish supported private deployment with networking, storage, recovery and security validation before production claims.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
