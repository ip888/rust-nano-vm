# rust-nano-vm

**Sub-second cold-start and fork for enterprise Java workloads.** A KVM
microVM engine that snapshots a fully booted and warmed guest — kernel,
userspace, JVM heap after JIT — and forks new copies in milliseconds
using `MAP_PRIVATE` copy-on-write memory.

Spring Petclinic end-to-end: **67 s cold boot → 3 ms warm restore (p50)**
on a 2015-era Broadwell laptop. See [Benchmarking](benchmarking.md) for
the full harness and methodology.

## Why this exists

- **Spring Boot cold-start: 67 s → 3 ms** — measured on Spring Petclinic.
- **CI integration-test boot: 10–60 s per `@SpringBootTest` → ~200 ms.**
- **Kubernetes HPA scale-out:** sub-second ready pods instead of 30–60 s
  JVM warmup.
- **Multi-tenant JVM SaaS:** fork-per-tenant with warmed context, KVM
  isolation, ~10 MB and <200 ms per tenant.

No changes to your application code. Any JDK — OpenJDK, Corretto, Zulu,
Oracle. Your database wherever it lives.

## How it compares

| Approach | Code changes | Build changes | Any JDK | Snapshots kernel + JVM |
|---|---|---|---|---|
| CRaC (JEP 462) | Yes | No | OpenJDK with CRaC | No (JVM only) |
| AWS Lambda SnapStart | No | No | Lambda-provided | Yes, Lambda only |
| GraalVM Native Image | Yes | Yes | GraalVM only | — (AOT binary) |
| Spring AOT | Minimal | Yes | Any | No |
| **rust-nano-vm** | **No** | **No** | **Any** | **Yes** |

## Target platforms

Linux + KVM on x86_64 (Intel VT-x, AMD-V). OpenShift and vanilla
Kubernetes are first-class deployment targets. ARM64 is a v2 goal.

## Where to go next

- [Quickstart](quickstart.md) — build, run the mock backend, take a
  snapshot, fork from it.
- [KVM host setup](kvm-host.md) — the real backend needs `/dev/kvm`.
- [Concepts](concepts.md) — crates, layering, the `Hypervisor` trait.
- [SDKs and API](sdk/index.md) — CLI, HTTP, Java SDK, Testcontainers.
- [Operator guide](operator-guide.md) — Kubernetes operator
  (merged, **not yet in a tagged release**).
- [Security](security.md) — signed releases, SBOM, threat model.

## Status

This site tracks `main`. The latest tagged release is `v0.0.3`. Features
merged after `v0.0.3` (notably the Kubernetes operator) are documented
here with an **unreleased** badge until they ship in a tag.
