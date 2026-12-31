# Java cold-start quickstart

This developer preview warms a pinned Spring Petclinic application in a Linux/KVM microVM, captures the running guest and checks three independent copies. Use a disposable test environment. The script **edits owner 1 in the sample H2 database**. It also builds a local Docker image tagged `nanovm-java-rootfs:local`.

See the [Intel acceptance record](intel-kvm-acceptance.md) to reproduce the tested revision. The demo exercises ProcessFleet directly. The REST API, Testcontainers on KVM, external databases and production workloads need separate validation.

## Obtain and identify the source

Install Git, Rustup, the repository-pinned Rust toolchain, JDK 17+ and Maven first. Start with a fresh checkout to avoid stale hook JARs in module target directories. Confirm that `mvn --version` reports Java 17 or newer.

```sh
git clone https://github.com/ip888/rust-nano-vm.git
cd rust-nano-vm
git rev-parse HEAD
cargo build --workspace --locked
cargo test --workspace
(cd clients/java && mvn -B install)
(cd clients/java-testcontainers && mvn -B verify)
```

The portable commands exercise the default Rust workspace and Java clients. A successful mock run cannot establish hardware acceptance.

## Prerequisites and preflight

- Linux x86_64 with accessible /dev/kvm.
- Rustup, the pinned toolchain in rust-toolchain.toml (1.100.1 at the reviewed commit) and x86_64-unknown-linux-musl target.
- Docker with Buildx; network access for the pinned kernel, images, JDK and Petclinic source.
- Bash, git, make, gcc, ld, bc, bison, flex, perl, cpio, gzip, find, tar, xz, sha256sum and curl. The JDK fetch requires curl even when the kernel download uses wget. See [KVM host setup](kvm-host.md).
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

Require exit 0, three distinct matching hook acknowledgments, HTTP 200 from both endpoints on every fork, isolated H2 updates and successful cleanup. The script changes the city from Madison to NanoSeed before capture. Each copy must inherit NanoSeed and retain its own subsequent edit. The original must still show NanoSeed after all edits.

The fork timers all start before the restore call. Restore includes the worker launch, kernel reseed and Java hook gate. Readiness ends at the first byte of an HTTP 200 from `/nanovm-ready` on port 8081, a file created during warmup. The application timer ends at the first byte of a successful `/vets.html` response on port 8080. These durations overlap. The H2 checks run separately.

For failures, see [KVM host setup](kvm-host.md). Keep both the kernel and Java checks enabled.

## 2. Bring your own Spring Boot application (development work)

The reference rootfs under `tools/java-rootfs/` is the integration point:

1. Copy `tools/java-rootfs/` to a new directory, e.g. `tools/my-app-rootfs/`.
2. Adapt the Dockerfile/rootfs packaging to include your own executable JAR. The current Dockerfile clones and builds pinned Petclinic source; fetch.sh downloads the JDK, not a Petclinic JAR. Generic OCI image onboarding is development work, not a supported public-main workflow.
3. Edit `warmup.sh` to drive **your** HTTP endpoints until JIT is warm —
   hit `/actuator/health`, exercise the request handlers you care about, and
   wait until p99 latency stabilises. JIT state is captured by the snapshot;
   anything you do not exercise before the snapshot stays cold.
4. Adapt `warmup.sh` to publish the readiness file on completion. The reference `init.sh` serves it on port 8081.
5. Rebuild using the adapted directory's build script. Verify it emits the initramfs and test the custom launch and warmup paths. The unmodified Petclinic builder does not package an arbitrary application.

For a stateful application (JDBC, Kafka, gRPC clients), see
[Section 3](#3-wire-the-fork-hook) below — sockets captured at snapshot time
are useless after a fork.

## 3. Wire the fork hook

A fork of a snapshotted JVM can inherit byte-identical
`SecureRandom`/`DRBG`/`SHA1PRNG` state. Fresh kernel entropy alone is not
enough; the JVM caches its seed. The reference rootfs bundles the Spring Boot starter and both Java harnesses require an acknowledgment. It confirms receipt of the fork event. Verify application-specific listener behavior separately. Build the libraries locally first (publication of Maven artifacts is not established):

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
  --forks 20 --warmup 3 --progress-every 1
```

The JVM benchmark waits for the original guest to reach `NANOVM_PETCLINIC_READY` before capture. It measures 20 restores after three discarded warmups. Each warm sample times `hv.restore()`, including kernel reseeding and the Java acknowledgment. Warm forks do not wait for a new READY marker or probe HTTP. Use step 1 for those HTTP measurements.

Only cold snapshots wait for a fresh READY marker in the restored guest.
The [Spring starter](../clients/java-fork-hook-spring-boot-starter/README.md)
in this checkout handles an ID published before the watcher starts. It
acknowledges recovery only after all listeners succeed. A standalone
`watcher.start()` treats an existing ID as its baseline. Use
`startIncludingCurrent()` after registering listeners to process an
already present ID. Make recovery idempotent because restarting a JVM
can deliver the same ID again.

Cold startup can still exceed the host timeout. Keep the acknowledgment
gate enabled and verify the guest contains the intended starter build.
This warm run provides no cold acceptance result. The JVM benchmark does
not accept `--fork-mode`.

## 5. Fork on demand

The `nanovm-jvm-bench` run from step 4 already forks `--forks` times off
the warm snapshot it captured. For a separate agent-only test, reuse the JVM-capable kernel with a small agent initramfs. This exercises the vsock entropy seal without running Java.

```sh
KERNEL_PROFILE=jvm tools/kernel/build-tiny-kernel.sh
NANOVM_INIT=agent tools/initramfs/build-initramfs.sh
cargo run --release --features kvm -p bench --bin nanovm-fork-bench -- \
  --kernel tools/kernel/cache/bzImage-jvm \
  --initrd tools/initramfs/cache/initramfs-agent.cpio \
  --fork-mode safe \
  --forks 100 \
  --warm-pool 10 \
  --alive 50
```

`nanovm-fork-bench` defaults to `--fork-mode unsafe-fast` — the
post-fork entropy seal is disabled in that mode. The command above selects
`safe` to enable the agent seal. The sequential timer measures wall time
around `hv.restore()`. It excludes teardown and never probes Java or HTTP.
Do not use unsafe-fast for tenant workloads.

`--warm-pool N` pre-restores N children into a pool and benches pulls from
it (apples-to-apples cold-vs-warm comparison on the same snapshot).
`--alive N` keeps N forks alive while the host measures per-fork RSS / PSS;
record the workload and measurement method. For parallel-fork timing
specifically, use the sibling `nanovm-parallel-fork-bench` binary.

Each fork gets a private copy-on-write memory space; the resident set grows
only with pages the fork writes. Historical agent-only measurements are not representative of arbitrary JVM workloads.

The control-plane REST API exists, but generic application boot through it and reliable post-restore state handling are pending acceptance. Treat routing and tenant execution as evaluation work.

## 6. Verify on your hardware before publishing numbers

The [benchmark records](../BENCHMARKS.md) describe specific workloads and hosts. Before
quoting a figure for your deployment, re-run the harness on the hardware you
will actually ship on — cold boot latency, snapshot write time, and per-fork
restore all vary across CPU generations, SSD models, and host memory
pressure. Save `git rev-parse HEAD`, local changes, artifact hashes, host
configuration, exact commands, exit codes and raw logs. Report failed
attempts and distinguish first and subsequent restores.

## Known limitations of the 0.0.x release

- **Platform:** Linux + KVM on x86_64 only. ARM64 is a v2 goal.
- **Guest networking:** smoltcp port forwarding exists in the reference demo; real application connectivity, outbound networking and DNS are not generally validated.
- **Snapshot distribution:** snapshots are local files. A signed-snapshot
  distribution path is in `docs/signed-releases.md` but not wired for
  general consumption yet.
- **Starters:** Spring Boot only. Micronaut and Quarkus users wire the core
  library by hand.
- **No SLA.** Developer preview only. Application-specific state refresh, generic images, external dependencies, storage, networking and production readiness need separate validation.

## When *not* to use this

See [`docs/java-vs-crac-snapstart-leyden.md`](java-vs-crac-snapstart-leyden.md)
for an honest comparison with CRaC, AWS Lambda SnapStart, Project Leyden, and
GraalVM Native Image. For many deployments one of those is the better fit;
this guide assumes you have read that page and decided a kernel-level
snapshot is what you want.

### Optional pacing for the API acceptance recorder

For the [three-copy API trial](intel-kvm-acceptance-2026-12-29.md)
on a memory-constrained Intel laptop, set the paths to the verified
guest and release binaries and use a fresh private output directory.

```sh
python3 -B tools/java-demo/measure.py "$work/timed-api" \
  --api-server "$server" --worker "$worker" --jailer "$jailer" \
  --kernel "$kernel" --initramfs "$archive" --pace-forks
```

This option waits up to 60 seconds before each fork for Linux full memory
PSI avg10 to fall below 1 percent. It leaves all abort conditions and
the Java acknowledgment deadline in place. Report each pre_fork_wait_s
separately from the snapshot and fork POST elapsed_us values. Include
the waits in full trial wall time. Do not compare paced and unpaced runs
as if the admission conditions were identical.
