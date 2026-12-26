# Java cold-start: rust-nano-vm vs CRaC, AWS SnapStart, Leyden, and GraalVM

An honest comparison of the four main approaches to killing JVM cold-start,
and where `rust-nano-vm` actually fits. If your deployment matches one of
the alternatives below, use the alternative — they are each better than
`rust-nano-vm` inside their supported envelope.

## The four alternatives

### CRaC — Coordinated Restore at Checkpoint (JEP 462)

- **How it works.** OpenJDK builds with CRaC checkpoint the JVM process to
  disk with CRIU, restore it later as a fresh process on the same host.
  Restore is sub-second for a warmed Spring Boot application.
- **Requires.** OpenJDK with CRaC (Azul Zulu, Liberica, Bellsoft; not Oracle
  JDK). Application code change: every long-lived resource that holds an
  OS handle (DB connection, file, socket, thread pool) must implement the
  `org.crac.Resource` interface's `beforeCheckpoint` / `afterRestore` hooks.
  Frameworks (Spring, Micronaut, Quarkus) ship adapters that cover most of
  this, but application-held handles still need manual work.
- **Best fit.** Same-host, same-JDK, small operations team willing to adopt
  the checkpoint lifecycle in application code. The 50-250 ms restore wins
  almost every benchmark when the application fits the model.
- **Worse fit.** Mixed-JDK fleets (Oracle JDK, Zing), applications that
  cannot be re-architected around `Resource` hooks, and multi-tenant
  deployments where a single process restore does not give per-tenant
  isolation.

### AWS Lambda SnapStart

- **How it works.** AWS takes a Firecracker microVM snapshot of the Lambda
  worker after init, then restores it on every subsequent invoke. The
  snapshot is managed by AWS; developers do not see it.
- **Requires.** AWS Lambda, Java 11/17/21 managed runtime. No application
  code change beyond standard SnapStart hooks (`BeforeCheckpoint`,
  `AfterRestore`) for entropy / socket rotation.
- **Best fit.** Workloads that already run (or can run) on Lambda. Zero
  operations overhead; AWS manages the snapshot lifecycle.
- **Worse fit.** Anything not on Lambda — on-prem, private cloud, OpenShift,
  EKS/GKE/AKS, bare metal. AWS Lambda Managed Instances extends part of this
  model, but the SnapStart-style restore is Lambda-only.

### Project Leyden (JEP 483, 515, 519)

- **How it works.** Ahead-of-time class loading + linking + method profiling
  + compiled method caching baked into the JVM at build time. The warmed-up
  cache ("AOT cache") is loaded on each JVM start, cutting startup from
  seconds to hundreds of milliseconds.
- **Requires.** OpenJDK 24+ (preview in 21/22, production path landing
  through 2026). Build-time change: run the application once in training
  mode, then ship the cache alongside the JAR.
- **Best fit.** Applications that want cold-start improvements inside a
  **standard JVM process model**, no snapshots, no external orchestrator.
  Still a fresh process on every start — the JIT inherits the AOT profile
  rather than restoring a running heap.
- **Worse fit.** Workloads that need true "resume from mid-flight" (an
  already-authenticated-against-an-upstream JVM, a warmed cache full of
  tenant data). Leyden accelerates the start; it does not restore state.

### GraalVM Native Image

- **How it works.** Closed-world AOT compilation of the application to a
  native binary. No JVM at runtime; cold start is tens of milliseconds and
  heap is 10× smaller.
- **Requires.** GraalVM build (10+ min AOT compile for a Spring Boot app).
  Reflection metadata for every reflective call; Spring AOT and Micronaut
  AOT take most of the pain out, Quarkus is designed around it.
- **Best fit.** Serverless, CLI tools, scale-to-zero. Where the operational
  cost of the build-time constraints is lower than the cold-start win.
- **Worse fit.** Applications heavy in bytecode generation (Hibernate,
  Mockito, many IoC containers), tools that need runtime class loading, and
  teams that cannot absorb the 10-minute build time or the reflection
  metadata churn.

## Where rust-nano-vm fits

`rust-nano-vm` snapshots the **entire VM** — kernel, userspace, JVM heap
after warmup. A fork is a `MAP_PRIVATE` copy-on-write clone of that whole
memory image. Properties that follow:

- **No application code change.** The JVM does not know it was snapshotted.
  Every OS handle in the guest is restored exactly as captured, because the
  kernel itself is captured.
- **Any JDK.** OpenJDK, Corretto, Zulu, Oracle, Zing. The engine does not
  touch the JVM; it snapshots the OS.
- **Any host.** Runs on any Linux with KVM. Not Lambda-only, not
  AWS-only. On-prem, OpenShift, Kubernetes, a laptop.
- **Fork-many.** One snapshot, N isolated restores. Each restore is a fresh
  kernel, fresh PID space, fresh network namespace. For multi-tenant JVM
  SaaS (fork-per-tenant) and HPA scale-out this is the shape that CRaC's
  single-process restore does not give.

Trade-offs relative to the alternatives:

- **Heavier machinery.** You run KVM, a jailer, a VMM, and a snapshot store.
  CRaC and Leyden run inside the JVM; SnapStart hides this in managed AWS;
  GraalVM produces a plain binary.
- **Published fork cost is `restore()` only.** The `~3 ms` figure in
  `BENCHMARKS.md` is the raw `MAP_PRIVATE` fork syscall wall-clock. The
  end-to-end "fork → first authenticated response" latency on a safety-first
  configuration (entropy reseed, Java hook poll, port proxy) is tens to
  hundreds of milliseconds, not 3 ms. See `BENCHMARKS.md` §4 and
  [`java-cold-start-quickstart.md`](java-cold-start-quickstart.md) §4.
- **Captures a snapshot of a specific kernel.** Kernel upgrades invalidate
  the snapshot; you re-warm and re-snapshot on kernel changes.
- **Networking after fork needs care.** Every forked guest has the captured
  IP; the engine resets the network policy on restore and provides host
  port forwards, but if your application caches `InetAddress.getLocalHost`
  at startup it will see the capture-time value in every fork.
- **Entropy after fork needs the hook.** Addressed by the Java fork hook,
  but it is a real step: a fresh kernel entropy pool alone does not flush
  `SHA1PRNG` or cached DRBG state inside the JVM.

## Pick-one cheat sheet

| Your situation | Use |
|---|---|
| Lambda-only, on AWS, want managed cold start | **SnapStart** |
| Any Linux host, OpenJDK with CRaC, team OK with `Resource` hooks | **CRaC** |
| Want faster startup inside a normal JVM process, no snapshots | **Leyden** |
| Serverless/CLI, tolerate 10-min AOT compile and reflection metadata | **GraalVM Native Image** |
| Any JDK, on-prem/K8s/OpenShift, need fork-per-tenant from a warmed JVM | **rust-nano-vm** |
| Need all of the above, cannot pick | Measure one week of production cold-start cost; a single approach usually wins by a factor > 10 |

## Caveats

- Numbers in `BENCHMARKS.md` are from an Intel Broadwell laptop. Modern Xeon
  and Ryzen will run every approach above faster; the relative ordering
  usually stays the same, but published absolutes are a floor.
- CRaC, SnapStart, and Leyden are moving targets. This page reflects the
  state as of 2026-12. Re-check before making a vendor decision.
- `rust-nano-vm` is pre-1.0. It is intended for evaluation on your own
  hardware; there is no hosted service and no SLA in this release.
