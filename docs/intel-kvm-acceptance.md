# Intel KVM acceptance, 2026-12-28

**PASS for the warm Petclinic reference flow** on [`89117be8b93be29e9a7ec2c99ca4764d14f76bd9`](https://github.com/ip888/rust-nano-vm/commit/89117be8b93be29e9a7ec2c99ca4764d14f76bd9). Source tree `119a267c9ae276dc6c0b042db9cccceba88f5093` was clean before and after the run. This is one developer-preview experiment on one laptop. Public main at review lacked the integrated fixes.

## What happened

```sh
NANOVM_TIMING=1 NANOVM_SERIAL_STDERR=1 tools/java-demo/run.sh --forks 3
```

The command and independent checks exited 0. The command ran from 14:32:47 to 14:39:48 EST including the build. Timings below exclude compilation and packaging.

- **Initial startup.** The guest reported TCP open at 39.220 s of guest uptime, health HTTP 200 at 40.150 s, 828 successful JIT warmup requests with zero failures and READY at 69.242 s.
- **Host observation.** From before VM creation, the first successful readiness response arrived at 69.855 s and the application response at 69.881 s. Both returned HTTP 200. The demo edited H2 and verified the change by 70.493 s.
- **Snapshot.** Capturing the warm VM took another 35.645 s. All three restores used that same snapshot, in order, with earlier copies still alive.

| Copy | Restore including Java gate | Readiness HTTP 200 | Petclinic HTTP 200 | Final city |
|---|---:|---:|---:|---|
| First | 25,262.931 ms | 25,343.278 ms | 31,489.541 ms | NanoFork1 |
| Second | 797.530 ms | 809.846 ms | 1,158.028 ms | NanoFork2 |
| Third | 189.652 ms | 206.802 ms | 346.770 ms | NanoFork3 |

All three columns start just before the corresponding ProcessFleet restore. **Do not add them.** Restore includes worker launch, reseeding and the matching Java acknowledgment. The host probes `:8081/nanovm-ready` and then `:8080/vets.html`. HTTP timers stop at the first byte of the response that passed status validation and include any previous attempts. The readiness file is inherited from warmup. It cannot prove the child has refreshed application state.

The first worker spent 24.367 s in the interval from reseed completion to Java gate completion. Its engine log recorded 491 major faults and 398,929,920 bytes read during restore. The laptop was under memory pressure with swap in use. The run cannot isolate the cause of the delay. Keep the first sample visible. Three samples cannot establish a reliable tail percentile or a startup speedup.

## Correctness and teardown

- The engine required reseeding and a Java acknowledgment within its 60 s hook timeout. The demo read `/run/nanovm/fork_id` and `/run/nanovm/fork_hook_done` via vsock. All three pairs matched and their IDs were distinct. This checks event delivery and acknowledgment. It cannot prove that every application secret was rotated.
- The demo changed George Franklin's city from Madison to NanoSeed before capture. Each child had to read NanoSeed, edit the same row, then retain its own value after **all** writes. The original still showed NanoSeed.
- Four concurrent VMM worker processes each held descriptors for `/dev/kvm`, a VM and one vCPU. Cleanup destroyed all four VMs and deleted the snapshot. The worker list, socket directories, snapshot tree, Docker containers and original Docker tag matched their pre-run state. All four recorded application ports refused further connections.
- The trace includes 12 early TCP refusals, four proxy resets and agent reconnections around snapshot and restore. The probes allowed retries within their deadlines. All eight required host HTTP status checks and all H2 checks passed.
- The demo uses ProcessFleet directly. It does not validate the control plane, Testcontainers against real guests, external databases, production isolation or other hardware. Cold snapshots can race Java watcher startup. The clean checkout avoided stale module artifacts. See [#451 review](https://github.com/ip888/rust-nano-vm/pull/451) for those limitations.

## Reproduce the tested code

Use a fresh worktree of the existing repository. This revision includes unmerged changes. The original local checkout and remote main were left in place. The linked documentation is a follow-up to [#462](https://github.com/ip888/rust-nano-vm/pull/462).

```sh
git fetch origin refs/heads/verify/intel-20261228
git worktree add --detach ../intel-replay 89117be8b93be29e9a7ec2c99ca4764d14f76bd9
cd ../intel-replay
git rev-parse HEAD
git status --porcelain
```

| Input | Commit |
|---|---|
| Remote main at review | `1523261d151ed146a77720784a3dd351ff0349c6` |
| [#461](https://github.com/ip888/rust-nano-vm/pull/461) guest timers and TCP | `53b504c4e0a3c58f084095516df53e35c3f3d2b6` |
| [#451](https://github.com/ip888/rust-nano-vm/pull/451) Java guest hook, includes #461 | `fee4e98a1ec5646671543b0db38d64ee527601e9` |
| [#462](https://github.com/ip888/rust-nano-vm/pull/462) documentation | `7a129d844d015c3ebfeea409eab0ad6a34f2a71e` |
| [#463](https://github.com/ip888/rust-nano-vm/pull/463) cross-worker fork IDs | `1fa003254c678d6378f426a44c03bb6d3d1d0180` |
| [#464](https://github.com/ip888/rust-nano-vm/pull/464) agent benchmark vsock | `ad38c3d5918326d3f1c32c4cf54522460d8b16e2` |
| [#465](https://github.com/ip888/rust-nano-vm/pull/465) Java HTTP, acknowledgment and state verification | `260496e254ee495b4eaaed9acd9d4780b21191cc` |

## Environment and build

- Intel Core i5-5250U at 1.60 GHz, two cores and four threads, VT-x, 7.7 GiB RAM, NVMe, Btrfs. Arch Linux x86_64, kernel 7.2.11-arch1-1. KVM API 12, TSC deadline capability 1. Shared laptop with swap in use. No cache flush, CPU pinning or dedicated benchmark host.
- Rust 1.100.1, two build jobs, musl target for the agent, GCC 16.2.1, Docker 29.9.2, Buildx 0.38.1, host Temurin 21.0.5 and Maven 3.10.3.
- One vCPU, 2048 MiB per Java VM, Linux 6.12 JVM profile, Oracle JDK 21.0.5 with ZGC and a 1 GiB maximum heap, [Spring Petclinic](https://github.com/spring-projects/spring-petclinic/tree/500158f732419217507c7656904b8e6aa1bcc0d6) with in-memory H2. The reference app and JDK are specific to this run.
- Fresh Git worktree and build outputs on an existing host. Kernel and Java client builds started at `604ff847e001e78612233abfbb5634f201de7ada` (#451 plus #462). Their sources did not change during integration. The demo rebuilds the release binaries, agent, hook JARs and rootfs. Kernel and JDK archives were fetched and verified in this worktree before the demo. Docker base layers and Cargo downloads could come from local cache.
- A local `DOCKER_BIN` wrapper substituted the tag `nanovm-java-rootfs:intel-verify-20261228` for `nanovm-java-rootfs:local` to preserve the existing image. It added `--no-cache-filter petclinic-builder` to Buildx to force a fresh checkout and Maven build of Petclinic. No guest checks were disabled. Use a disposable Docker context if you already have an image with the default tag.

## Commands and checks

Run the [Quickstart preflight](java-cold-start-quickstart.md#prerequisites-and-preflight) first. Three initial tool checks exited 1 because Maven was unavailable on the default PATH. Selecting the installed JDK and Maven in the shell resolved it. The full preflight exited 0. The commands below use repository-relative paths and group checks by topic. Kernel compilation, the Maven builds and early Rust tests overlapped. The release packages were also built individually before the demo. The test environment used `CARGO_BUILD_JOBS=2`, `CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0`, an isolated debug target and a fresh Maven repository with a 384 MiB Maven heap. Release builds used the normal worktree target directory.

```sh
cargo build --workspace --locked
cargo test --workspace
(cd clients/java && mvn -B install)
(cd clients/java-testcontainers && mvn -B verify)
(cd clients/java-fork-hook && mvn -B -DskipITs install)
(cd clients/java-fork-hook-spring-boot-starter && mvn -B -DskipITs install)

KERNEL_PROFILE=jvm tools/kernel/build-tiny-kernel.sh
NANOVM_STRICT_PINS=1 tools/java-rootfs/fetch.sh tools/java-rootfs/cache
NANOVM_INIT=agent tools/initramfs/build-initramfs.sh
NANOVM_INIT=agent-fork-test tools/initramfs/build-initramfs.sh
cargo build --features kvm -p nanovm-vmm-child
cargo test --features kvm -p vm-kvm
cargo test -p virtio-net --all-features tcp_proxy
cargo test --features kvm -p vm-kvm --lib restored_vcpu_keeps_its_armed_apic_timer -- --nocapture
cargo test --locked -p bench --features kvm --bin nanovm-java-demo --bin nanovm-fork-bench
cargo test --features kvm -p bench --bin nanovm-jvm-bench
cargo fmt --all --check
cargo clippy --locked -p bench --features kvm --bin nanovm-java-demo --bin nanovm-fork-bench --no-deps -- -D warnings
(
  export NANOVM_TEST_KERNEL="$PWD/tools/kernel/cache/bzImage-jvm"
  export NANOVM_SNAPSHOT_DIR="$(mktemp -d "$PWD/test-snaps.XXXXXX")"
  cargo test -p vm-kvm --features kvm --test g4_fork_entropy_seal_boot -- --nocapture --test-threads=1
  bash scripts/soak-failure-gate.sh
  rmdir "$NANOVM_SNAPSHOT_DIR"
)
```

These builds and tests exited 0. The workspace recheck passed 996 tests with two ignored doctests. In order, Maven reported 8, 6, 15 and 5 passing tests. The Java client checks use portable fixtures. The hook builds omit integration tests. The JVM bench test target compiled with zero unit tests. The broad KVM suite ran before all guest fixtures were available, so its exit status alone cannot establish acceptance. The dedicated timer test ran without a skip, four TCP tests passed, all six G4 cases ran and the soak gate confirmed ten independent tick-producing forks. G4 includes explicit negative and opt-out test cases. The Java runs require both reseeding and acknowledgment.

## Other Quickstart measurements

The demo invoked `NANOVM_STRICT_PINS=1 SKIP_EXT4=1 tools/java-rootfs/build.sh`. The following runs reused its initramfs and kernel. Both exited 0 and left the isolated snapshot directory empty.

```sh
export NANOVM_SNAPSHOT_DIR="$(mktemp -d "$PWD/guest-snapshots.XXXXXX")"
NANOVM_TIMING=1 cargo run --locked --release --features kvm -p bench --bin nanovm-jvm-bench -- \
  --kernel tools/kernel/cache/bzImage-jvm \
  --initramfs tools/java-rootfs/cache/initramfs.cpio.gz \
  --snapshot-at warm --forks 20 --warmup 3 --progress-every 1
cargo run --release --features kvm -p bench --bin nanovm-fork-bench -- \
  --kernel tools/kernel/cache/bzImage-jvm \
  --initrd tools/initramfs/cache/initramfs-agent.cpio \
  --fork-mode safe --forks 100 --warm-pool 10 --alive 50
rmdir "$NANOVM_SNAPSHOT_DIR"
unset NANOVM_SNAPSHOT_DIR
```

- **Direct JVM.** The original guest reached READY at 62.185 s of guest uptime. Snapshot creation took 24.884 s. The first three restores took 12.908 s, 1.088 s and 321.370 ms and were discarded. The first counted restore took 279.035 ms. Across 20 counted restores the harness reported p50 422.586 ms and a range of 91.320–1,498.179 ms. It rounds `(n−1) × p` to a zero-based index, so p50 here is the 11th ordered observation. All 23 restores completed both gates. This measures direct `hv.restore()` without fleet startup, a new READY wait or HTTP.
- **Agent only.** 128 MiB guest with the JVM-capable kernel, vsock and required entropy seal. The harness reported p50 18.264 ms across 100 restores. The separate density phase kept 50 alive. The pool recorded 95 hits and five misses. Its hit-only latency excludes fallback restores. None of these observations measure Java latency.

See the [timing excerpts and artifact hashes](intel-kvm-acceptance.txt) and [historical correction](../BENCHMARKS.md#december-27-provenance-correction). The original December 27 invocation and raw data remain unverified. The current run uses a different guest gate and cannot recover those results.

[PR #466](https://github.com/ip888/rust-nano-vm/pull/466) is a separate packaging follow-up. Its host Maven test seeded stale JARs and checked the rebuilt archive entries against the two guest JARs used here. It is outside the tested integration SHA.
