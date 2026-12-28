# Java cold-start quickstart

Developer-preview reference flow: boot and warm Spring Petclinic in a Linux/KVM microVM, take a snapshot, fork it and probe HTTP. The public main reviewed on 2026-12-28 (`1523261`) passed portable CI, but a clean-clone hardware-backed run is pending. Known open fixes: [#461](https://github.com/ip888/rust-nano-vm/pull/461) and [#451](https://github.com/ip888/rust-nano-vm/pull/451). This is not a production deployment guide.

## Obtain and identify the source

Install Git, Rustup, the repository-pinned Rust toolchain, JDK 17+ and Maven first.

```sh
git clone https://github.com/ip888/rust-nano-vm.git
cd rust-nano-vm
git rev-parse HEAD
cargo build --workspace --locked
cargo test --workspace
(cd clients/java && mvn -B install)
(cd clients/java-testcontainers && mvn -B verify)
```

For the review baseline use commit `1523261d151ed146a77720784a3dd351ff0349c6`. The portable tests require Rust, JDK 17+ and Maven; they do not boot real guests.

## Prerequisites and preflight

- Linux x86_64 with accessible /dev/kvm.
- Rustup, the pinned toolchain in rust-toolchain.toml (1.100.1 at the reviewed commit) and x86_64-unknown-linux-musl target.
- Docker with Buildx; network access for the pinned kernel, images, JDK and Petclinic source.
- Bash, git, make, gcc, ld, bc, bison, flex, perl, cpio, gzip, find, curl or wget. See [KVM host setup](kvm-host.md).
- Sufficient RAM and disk space for the kernel build, Docker layers and multiple 2 GiB guest snapshots. First builds may take substantially longer than cache-warm runs.

```sh
test "$(uname -s)" = Linux
test "$(uname -m)" = x86_64
test -r /dev/kvm && test -w /dev/kvm
# Stronger optional check (Python 3 required): actual KVM API access.
python3 -c 'import os,fcntl; fd=os.open("/dev/kvm",os.O_RDWR); assert fcntl.ioctl(fd,0xAE00,0)==12; os.close(fd)'
rustup show active-toolchain
rustup target add x86_64-unknown-linux-musl
docker version
docker buildx version
df -h .
```

Resolve failures before proceeding; do not disable entropy checks to pass the demo.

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

Successful first run requires exit code 0 and HTTP 200 for each requested fork. Record the commit, host, restore time, readiness and HTTP response separately. The reviewed demo does not yet enforce the full Java-side fork-hook acknowledgment. If that fails, read
[`docs/kvm-host.md`](kvm-host.md) and fix the host before continuing.

## 2. Bring your own Spring Boot application (development work)

The reference rootfs under `tools/java-rootfs/` is the integration point:

1. Copy `tools/java-rootfs/` to a new directory, e.g. `tools/my-app-rootfs/`.
2. Adapt the Dockerfile/rootfs packaging to include your own executable JAR. The current Dockerfile clones and builds pinned Petclinic source; fetch.sh downloads the JDK, not a Petclinic JAR. Generic OCI image onboarding is development work, not a supported public-main workflow.
3. Edit `warmup.sh` to drive **your** HTTP endpoints until JIT is warm —
   hit `/actuator/health`, exercise the request handlers you care about, and
   wait until p99 latency stabilises. JIT state is captured by the snapshot;
   anything you do not exercise before the snapshot stays cold.
4. Edit `init.sh` so the guest signals ready on `NANOVM_READY_PORT` once
   your warmup is complete.
5. Rebuild using the adapted directory's build script. Verify it emits the initramfs and test the custom launch and warmup paths. The unmodified Petclinic builder does not package an arbitrary application.

For a stateful application (JDBC, Kafka, gRPC clients), see
[Section 3](#3-wire-the-fork-hook) below — sockets captured at snapshot time
are useless after a fork.

## 3. Wire the fork hook

A fork of a snapshotted JVM can inherit byte-identical
`SecureRandom`/`DRBG`/`SHA1PRNG` state. Fresh kernel entropy alone is not
enough; the JVM caches its seed. The Spring Boot starter exists as a library, but guest rootfs integration and enforcement of its acknowledgment are pending. Build the libraries locally first (publication of Maven artifacts is not established):

```sh
(cd clients/java-fork-hook && mvn -B -DskipITs install)
(cd clients/java-fork-hook-spring-boot-starter && mvn -B -DskipITs install)
```

Then evaluate the starter dependency in your own application:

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

Use the existing Petclinic rootfs for this reproducible reference command. The bench boots, warms, snapshots and benchmarks in one invocation. Custom rootfs changes are a separate development task:

```sh
KERNEL_PROFILE=jvm tools/kernel/build-tiny-kernel.sh
NANOVM_STRICT_PINS=1 SKIP_EXT4=1 tools/java-rootfs/build.sh
cargo run --locked --release --features kvm -p bench --bin nanovm-jvm-bench -- \
  --kernel tools/kernel/cache/bzImage-jvm \
  --initramfs tools/java-rootfs/cache/initramfs.cpio.gz \
  --snapshot-at warm \
  --forks 20 --warmup 3
```

`--snapshot-at warm` tells the harness to drive the in-guest warmup to
completion before taking the snapshot. Use `--snapshot-at both` to also
capture a cold snapshot in the same run. The harness prints two tables per
BENCHMARKS.md §4:

- **Honest fork cost (restore only).** The raw `hv.restore()` wall-clock,
  historically measured; it is not application latency.
- **Time-to-ready.** `restore()` + wait for the guest's `READY` signal. This is a guest-side readiness measurement, not external HTTP readiness.

The current JVM benchmark does not accept --fork-mode. It configures a vsock guest and the default engine entropy seal but does not enforce the Java fork-hook acknowledgment. The --forks count excludes additional --warmup iterations. Full application readiness includes state refresh, networking and a successful application probe. The JVM benchmark has no wired host HTTP endpoint by default; use the reference demo for its HTTP probe.

## 5. Fork on demand

The `nanovm-jvm-bench` run from step 4 already forks `--forks` times off
the warm snapshot it captured. For a pure fork-throughput measurement (no
JVM workload required — small agent initramfs is enough), use
`nanovm-fork-bench`:

```sh
KERNEL_PROFILE=tiny tools/kernel/build-tiny-kernel.sh
NANOVM_INIT=agent tools/initramfs/build-initramfs.sh
cargo run --release --features kvm -p bench --bin nanovm-fork-bench -- \
  --kernel tools/kernel/cache/bzImage \
  --initrd tools/initramfs/cache/initramfs-agent.cpio \
  --fork-mode safe \
  --forks 100 \
  --warm-pool 10 \
  --alive 50
```

`nanovm-fork-bench` defaults to `--fork-mode unsafe-fast` — the
post-fork entropy seal is disabled, so the number is the raw
`restore()` syscall latency, not what a production tenant fork
costs. The shown command explicitly requests agent-level entropy sealing; this is not a full production readiness guarantee. Do not use unsafe-fast for tenant workloads.

`--warm-pool N` pre-restores N children into a pool and benches pulls from
it (apples-to-apples cold-vs-warm comparison on the same snapshot).
`--alive N` keeps N forks alive while the host measures per-fork RSS / PSS;
record the workload and measurement method. For parallel-fork timing
specifically, use the sibling `nanovm-parallel-fork-bench` binary.

Each fork gets a private copy-on-write memory space; the resident set grows
only with pages the fork writes. Historical agent-only measurements are not representative of arbitrary JVM workloads.

The control-plane REST API exists, but generic application boot through it and reliable post-restore state handling are pending acceptance. Treat routing and tenant execution as evaluation work.

## 6. Verify on your hardware before publishing numbers

Published numbers in `BENCHMARKS.md` are for a specific laptop CPU. Before
quoting a figure for your deployment, re-run the harness on the hardware you
will actually ship on — cold boot latency, snapshot write time, and per-fork
restore all vary across CPU generations, SSD models, and host memory
pressure. The harness prints enough detail to cite honestly.

## Known limitations of the 0.0.x release

- **Platform:** Linux + KVM on x86_64 only. ARM64 is a v2 goal.
- **Guest networking:** smoltcp port forwarding exists in the reference demo; real application connectivity, outbound networking and DNS are not generally validated.
- **Snapshot distribution:** snapshots are local files. A signed-snapshot
  distribution path is in `docs/signed-releases.md` but not wired for
  general consumption yet.
- **Starters:** Spring Boot only. Micronaut and Quarkus users wire the core
  library by hand.
- **No SLA.** Developer preview only. Full Java lifecycle gate, generic image flow, external dependencies, storage, networking and production readiness remain to be validated.

## When *not* to use this

See [`docs/java-vs-crac-snapstart-leyden.md`](java-vs-crac-snapstart-leyden.md)
for an honest comparison with CRaC, AWS Lambda SnapStart, Project Leyden, and
GraalVM Native Image. For many deployments one of those is the better fit;
this guide assumes you have read that page and decided a kernel-level
snapshot is what you want.
