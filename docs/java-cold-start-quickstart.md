# Java cold-start quickstart

Zero-to-first-warm-fork for a Spring Boot (or plain Java) application on a
Linux + KVM host. Target audience: a Java developer who has never touched the
engine before and wants to see `restore()` on their own machine.

This guide is the narrow public surface for the Java cold-start product line:
a stock JVM application is snapshotted warm, then restored or forked in
milliseconds. Everything else in the engine (templates, control-plane REST,
multi-tenant quotas) is optional for this path.

## Prerequisites

- Linux x86_64 with `/dev/kvm`. `ls -l /dev/kvm` must show your user in the
  `kvm` group, or `getent group kvm` must list you.
- Rust toolchain matching `rust-toolchain.toml`.
- Docker with `buildx`, `cpio`, `gzip`, and the Linux kernel build toolchain
  (only to build the guest kernel and rootfs once).
- JDK 17+ on the host to build your application, plus whatever JDK your
  application is packaged with for the guest.
- About 4 GiB of free disk for kernel + rootfs build caches, and another
  2–4 GiB free under `$HOME/.local/state/nanovm/` for snapshot files.
  Snapshots default to that path (XDG state dir); override with
  `NANOVM_SNAPSHOT_DIR=/path/to/dir`. The old `/tmp/nanovm-snapshots`
  default was dropped — a tmpfs-backed `/tmp` fills up writing a 2 GiB VM
  memory snapshot.

A fresh checkout on a 2015-era laptop runs the reference flow end-to-end in
under 15 minutes; subsequent runs reuse cached artefacts.

## 1. Build the guest kernel, rootfs, and binaries

Use the reference Petclinic flow to prove the engine works on this host
before you point it at your own application:

```sh
tools/java-demo/run.sh --forks 3
```

The script builds the pinned JVM-capable kernel, a pinned JDK + Petclinic
initramfs, `nanovm-jailer`, the KVM/smoltcp VMM, and the demo binary. It then
boots a VM, warms it, snapshots it, forks three isolated workers from the
snapshot, and prints restore, time-to-ready, and first-byte latency for each.

Successful first run means: jailer runs, KVM is reachable, the kernel boots,
the snapshot/restore path works on your hardware. If that fails, read
[`docs/kvm-host.md`](kvm-host.md) and fix the host before continuing.

## 2. Bring your own Spring Boot application

The reference rootfs under `tools/java-rootfs/` is the integration point:

1. Copy `tools/java-rootfs/` to a new directory, e.g. `tools/my-app-rootfs/`.
2. Replace the Petclinic JAR fetched by `fetch.sh` with your own application
   JAR (fat-jar, shaded, or Spring Boot executable — anything the JVM can run
   from `java -jar`).
3. Edit `warmup.sh` to drive **your** HTTP endpoints until JIT is warm —
   hit `/actuator/health`, exercise the request handlers you care about, and
   wait until p99 latency stabilises. JIT state is captured by the snapshot;
   anything you do not exercise before the snapshot stays cold.
4. Edit `init.sh` so the guest signals ready on `NANOVM_READY_PORT` once
   your warmup is complete.
5. Rebuild: `tools/java-rootfs/build.sh` emits `initramfs.cpio.gz`.

For a stateful application (JDBC, Kafka, gRPC clients), see
[Section 3](#3-wire-the-fork-hook) below — sockets captured at snapshot time
are useless after a fork.

## 3. Wire the fork hook

Every fork of a snapshotted JVM starts with byte-identical
`SecureRandom`/`DRBG`/`SHA1PRNG` state. Fresh kernel entropy alone is not
enough; the JVM caches its seed. Add the Spring Boot starter and the
auto-configuration wires the watcher in for you:

```xml
<dependency>
  <groupId>app.nanovm</groupId>
  <artifactId>nanovm-fork-hook-spring-boot-starter</artifactId>
  <version>0.0.3</version>
</dependency>
```

Outside Spring Boot, use `clients/java-fork-hook` directly:

```java
var reseeder = new SecureRandomReseeder().register(appSecureRandom);
var watcher = ForkIdWatcher.ofDefault().addListener(reseeder);
watcher.start();
Runtime.getRuntime().addShutdownHook(new Thread(watcher::close));
```

Application-managed secrets (JWT signing keys, session cookies, cached
`/dev/urandom` reads) are **your** responsibility: register a `ForkListener`
bean that rotates them. The starter will pick it up.

Micronaut and Quarkus users: wire the core library by hand for now. Framework
starters are deferred until there is demand.

## 4. Take the warm snapshot

Boot with your rootfs, let `warmup.sh` finish, then run the bench with your
initramfs — the bench boots, warms, snapshots and benchmarks in one invocation:

```sh
cargo run --release --features kvm --bin nanovm-jvm-bench -- \
  --kernel tools/kvm-images/cache/vmlinux \
  --initramfs tools/my-app-rootfs/initramfs.cpio.gz \
  --snapshot-at warm \
  --forks 10
```

`--snapshot-at warm` tells the harness to drive the in-guest warmup to
completion before taking the snapshot. Use `--snapshot-at both` to also
capture a cold snapshot in the same run. The harness prints two tables per
BENCHMARKS.md §4:

- **Honest fork cost (restore only).** The raw `hv.restore()` wall-clock,
  typically 2–7 ms on commodity hardware.
- **Time-to-ready.** `restore()` + wait for the guest's `READY` signal. For a
  warm snapshot this is the same order as restore cost; for cold snapshots it
  includes JIT rewarmup inside the child (tens of seconds).

**What the fork cost does not include:** the post-fork entropy reseed on the
host side, the Java fork-hook poll delay (≤50 ms by default), and port proxy
setup. For a workload that must serve the first request with fresh entropy
and fresh outbound sockets, the end-to-end "fork → first authenticated
response" latency is dominated by those steps, not by `restore()`. Measure it
on your own workload before quoting a number publicly.

## 5. Fork on demand

The `nanovm-jvm-bench` run from step 4 already forks `--forks` times off
the warm snapshot it captured. For a pure fork-throughput measurement (no
JVM workload required — small agent initramfs is enough), use
`nanovm-fork-bench`:

```sh
cargo run --release --features kvm --bin nanovm-fork-bench -- \
  --kernel tools/kvm-images/cache/vmlinux \
  --initrd tools/kvm-images/cache/agent-initramfs.cpio.gz \
  --forks 100 \
  --warm-pool 10 \
  --alive 50
```

`nanovm-fork-bench` defaults to `--fork-mode unsafe-fast` — the
post-fork entropy seal is disabled, so the number is the raw
`restore()` syscall latency, not what a production tenant fork
costs. For the production fork path (G4 seal held, agent reseeds
over vsock), use `nanovm-jvm-bench` as shown above, or pass
`--fork-mode safe` to `nanovm-fork-bench` with an initramfs that
carries `nanovm-agent`.

`--warm-pool N` pre-restores N children into a pool and benches pulls from
it (apples-to-apples cold-vs-warm comparison on the same snapshot).
`--alive N` keeps N forks alive while the host measures per-fork RSS / PSS
— this is where the 172 KiB headline comes from. For parallel-fork timing
specifically, use the sibling `nanovm-parallel-fork-bench` binary.

Each fork gets a private copy-on-write memory space; the resident set grows
only with pages the fork writes. Typical observed overhead: 172 KiB idle,
up to ~10 MiB for a request-handler path on top of a 500 MiB warmed Spring
Boot heap.

For the HTTP-service shape (one fork per request or per tenant), drive
`restore()` from your orchestrator and route traffic to the restored guest's
mapped port. The control-plane REST API under `/v1/snapshots/{id}/fork`
packages that flow if you prefer an HTTP integration over a library call.

## 6. Verify on your hardware before publishing numbers

Published numbers in `BENCHMARKS.md` are for a specific laptop CPU. Before
quoting a figure for your deployment, re-run the harness on the hardware you
will actually ship on — cold boot latency, snapshot write time, and per-fork
restore all vary across CPU generations, SSD models, and host memory
pressure. The harness prints enough detail to cite honestly.

## Known limitations of the 0.0.x release

- **Platform:** Linux + KVM on x86_64 only. ARM64 is a v2 goal.
- **Guest networking:** userspace smoltcp with port forwards works today; the
  TAP backend path is wired but off by default pending real-KVM checks.
- **Snapshot distribution:** snapshots are local files. A signed-snapshot
  distribution path is in `docs/signed-releases.md` but not wired for
  general consumption yet.
- **Starters:** Spring Boot only. Micronaut and Quarkus users wire the core
  library by hand.
- **No SLA.** This release is for developers to evaluate the engine on their
  own hardware. There is no hosted service behind it yet.

## When *not* to use this

See [`docs/java-vs-crac-snapstart-leyden.md`](java-vs-crac-snapstart-leyden.md)
for an honest comparison with CRaC, AWS Lambda SnapStart, Project Leyden, and
GraalVM Native Image. For many deployments one of those is the better fit;
this guide assumes you have read that page and decided a kernel-level
snapshot is what you want.
