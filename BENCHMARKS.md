# Benchmarks

Historical measurements for rust-nano-vm cold boot, snapshot restore and parallel fork-many. Raw harness: `crates/bench/src/bin/`.

**Status (2026-12-28):** public main `1523261` is a developer preview. The recorded results are not a fresh hardware-backed validation of that commit. Portable CI passed but could not open /dev/kvm. Record exact source revision, host, guest, cache state, sample count, mode and raw logs in new runs.

Numbers below reflect three passes:

- **Initial run (2026-10-14):** 10 cold / 10 restore / 50 parallel
  forks on a Broadwell laptop (tinyconfig guest).
- **Multi-run refresh (2026-11-10):** `--runs 100` cold + restore for
  variance statistics; `--runs N` parallel-fork harness landed in the
  same pass (tinyconfig guest).
- **Spring Petclinic end-to-end (2026-11-16):** first live JVM
  workload — Spring Boot 3.x + JDK 21 + ZGC in a 2 GiB guest
  booting the JVM-profile kernel. See **section 4**.

## Hardware & environment

| Item | Value |
|------|-------|
| CPU | Intel Core Broadwell @ 1.6 GHz, 1 logical core available |
| Host kernel | Linux 6.12.0 |
| Guest | Linux 6.12.0 tinyconfig + `nanovm-agent` (static musl PID 1) |
| Guest memory | 128 MiB |

This is a 2015-era laptop. Results are specific to that host and workload; measure performance on other hardware.

## What's measured

For application-level comparisons also measure initial startup, snapshot creation, first and subsequent forks, application state refresh, guest readiness, first successful HTTP response and cleanup. Label exactly what each timer includes. Engine restore and guest READY do not establish external application readiness.

**Cold boot** (`nanovm-boot-bench --mode cold`): clock starts at
`create_vm`, stops when `nanovm-agent: ready` appears on serial.
End-to-end: KVM create, memory alloc, bzImage + initramfs load,
kernel boot, userspace agent exec.

**Restore** (`nanovm-boot-bench --mode restore`): `hv.restore(snap)`
wall-clock on an in-memory snapshot handle. Each run destroys its VM
before the next starts — sequential latency floor, no CPU
contention between runs.

**Parallel fork-many** (`nanovm-parallel-fork-bench --forks N`): the
characteristic workload. Snapshot a golden VM, `std::thread::spawn`
N host threads each calling `hv.restore(snap)` concurrently via
`Arc<KvmHypervisor>`. Every fork lives on its own `MAP_PRIVATE`
copy-on-write (COW) mapping sharing pages with the golden until
written. With `--runs M`, the whole boot → snapshot → fork-N →
teardown cycle repeats M times and the harness prints across-run
variance (min / p50 / mean / p99 / stddev).

## Results

### 1. Cold boot — 100 runs (`--mode cold --runs 100`)

```
min  380 ms   p50 381 ms   p99 ~430 ms   max ~440 ms   mean ~390 ms
```

(Exact numbers from the 2026-11-10 run; `cold.p50 = 381.3 ms`.)

**First-pass 10-run outlier (683 ms) did not reappear at scale.** It
was a host-side TSC calibration miss that dropped the guest clock to
`refined-jiffies`. With 100 samples the tail is far tighter.

### 2. Restore from snapshot — 100 runs (`--mode restore --runs 100`)

```
min    2.3 ms
p50    2.6 ms
mean   2.9 ms
p99    3.9 ms
max    7.5 ms
```

**Speed-up vs cold boot (p50): 147.6×.** Snapshot creation itself is
a separate one-time ~50 ms cost.

The 100-run pass reported an upper-tail value of 3.9 ms versus 7.4 ms in the earlier 10-run sample — that 7.4 was a single-outlier artifact, not a persistent
tail. Typical restore cost is 2–3 ms with a ~2 ms spread; rare max
values at 7.5 ms (likely host scheduler jitter) are a real but
infrequent tail.

### 3. 50 parallel forks from one snapshot — single run

```
total wall-clock       : 472 ms         ← historical engine-level restores
per-fork distribution  :
    min  9.6 ms   p50 139 ms   p99 397 ms   max 412 ms   mean 162 ms

theoretical sequential : 8094 ms        (50 × mean 162 ms)
speed-up vs sequential :   17×

Δ host RSS             : +8.6 MiB       (per fork 172 KiB = 0.17 MiB)
```

The per-fork spread (9.6 → 412 ms) is **host CPU contention** on one
core: all 50 workers compete for one scheduler slot. On a 32-core
server this spread shrinks dramatically; total wall-clock stays
similar until forks saturate host cores.

### 3b. 50 parallel forks — 10-run across-run variance (`--forks 50 --runs 10`)

```
metric                        min      p50     mean      p99   stddev
total wall-clock            163.8    446.0    428.3    648.0    180.4  ms
per-fork p50                 27.9     53.1     60.0    110.6     27.4  ms
per-fork p99                 69.5    233.1    236.8    538.9    146.9  ms
speed-up                      4.2      9.5      9.6     14.2      3.1  ×

memory per fork (mean across runs) : 1036.0 KiB = 1.01 MiB
```

Reading the table:

- **Total wall-clock stddev is 180 ms (~42 % of mean)** — far wider
  than the ±5 % I'd guessed. Single-core scheduler contention
  dominates: 50 workers competing for one slot produces a heavy-tailed
  wall-clock. Best run was 164 ms (almost cache-hot across all 50
  forks); worst was 648 ms.
- **Per-fork p50 of 60 ms (mean across runs) is faster than the
  single-shot 139 ms** in section 3. The single-shot run paid a
  cold-cache tax on the first few forks; averaging across 10 batches
  reveals the steady-state mean.
- **Speed-up p50 of 9.5×** is lower than the single-shot 17×, for the
  same reason: lower per-fork mean means lower theoretical-sequential
  baseline, so parallel wall-clock looks less heroic against it. The
  absolute wall-clock is what matters for the product thesis
  (historical engine restores, not application readiness).
- **Per-fork memory of 1.01 MiB (mean) is 6× the single-shot 172 KiB.**
  This is a **measurement artifact**, not a regression in COW
  behaviour: `rss_before` is captured after the previous batch's
  teardown, but the host heap allocator doesn't return all pages to
  the kernel between batches. The "before" baseline drifts upward,
  so each batch's own delta looks larger than a cold-host snapshot.
  The single-shot 172 KiB number remains the honest "shared-page COW"
  figure for a fresh host.

The historical 172 KiB RSS delta per fork (128 MiB agent-only guests, one fresh-host batch) is not a JVM workload or a current density guarantee. RSS and PSS are different metrics; the later 0.68 MiB PSS result is also agent-only.

### 4. Historical Spring Petclinic guest-level warm restore (`nanovm-jvm-bench --forks 20`)

The target workload for the Java-enterprise pivot: Spring Boot 3.x
Petclinic on JDK 21 (ZGC, `-Xshare:auto` CDS) in a 2 GiB guest
booting a custom Linux 6.12 kernel (CONFIG_INET, CONFIG_VIRTIO_NET,
TMPFS, CGROUPS, etc. — see `tools/kernel/jvm.fragment`). First live
run: **2026-11-16**.

**Cold boot (one-shot, not a bench stat)** — fresh microVM, kernel
boot through to Spring binding `:8080` and serving `/actuator/health`:

```
kernel-boot-to-init:   2.6 s
init.sh → JVM fork:    0.0 s
JVM → :8080 bound:     32 s       (Spring Petclinic start on 1 vCPU)
health 200:            instant after :8080
first JIT-warmup hit:  0.0 s
jit warmup duration:   30 s       (warmup.sh pumps 4 URLs for 30 s)
total:                 ~67 s      cold to fully-warm-and-ready
```

67 s is one observed initial boot plus warmup, not a baseline for every workload or host.

**Warm snapshot restore — 20 forks after 3-fork warmup discard:**

```
--- WARM results ---
  n:      20
  p50:    3.37 ms
  p95:    3.60 ms
  p99:    3.64 ms
  mean:   2.99 ms
  range:  [2.38 ms, 3.64 ms]
  failures: 0/20
```

**Cold snapshot restore — same 20 forks, measured as fork + wait-for-READY:**

```
--- COLD results ---
  n:      20
  p50:    30.07 s
  p95:    31.08 s
  p99:    31.13 s
  mean:   30.41 s
```

Reading the cold numbers: **the fork cost itself is still ~2–7 ms**
(each per-fork line reports `restore=X.XXXms total=XX.XXs`). The
30 s is guest-side JIT warmup — the cold snapshot is taken at
`NANOVM_PETCLINIC_COLD` (the moment Spring binds `:8080`), so a
fork from it has to redo the 30 s `warmup.sh` loop to reach
`NANOVM_PETCLINIC_READY`. The warm snapshot captures the already-
JIT'd state, so every fork from it hits `NANOVM_PETCLINIC_READY`
within milliseconds of restore.

`nanovm-jvm-bench` prints TWO tables in cold vs warm mode:

- **"Honest fork cost (restore only)"** — the raw `hv.restore()`
  wall-clock. Warm and cold come out near-identical here (~3 ms)
  because the MAP_PRIVATE fork is the same syscall regardless of
  snapshot state. A ~1× speedup in this table is the correct
  signal that the fork mechanism is doing its job.
- **"Time-to-ready (product metric)"** — `hv.restore()` + wait
  for `NANOVM_PETCLINIC_READY` in the forked child. This is a guest marker metric, not first HTTP latency; cold forks rerun the JIT warmup.

The tables characterize different guest-level measurements. Historical 3.37 ms p50 is not first HTTP latency; fresh boot is a one-shot boot + warmup measurement, not a sampled like-for-like baseline. Do not publish a startup speed-up ratio from these different timers.

### Caveats specific to this workload

1. **Cold measurement is methodological, not a limitation.** Cold
   snapshot captures Spring at the moment the port opens, pre-
   warmup. The "time-to-ready" column measures fork + 30 s
   warmup-rerun inside the child; the "honest fork cost" column
   isolates the raw `restore()` wall-clock. First successful HTTP latency needs a host-accessible application probe; do not substitute estimates for measurements.
2. **Single JVM vendor.** Oracle JDK 21.0.5 only. Corretto, Temurin,
   Azul Zing numbers will differ, especially on CDS behavior.
3. **Minimal workload.** Petclinic is a canonical Spring Boot demo
   (H2 in-memory DB, Thymeleaf templates, no external deps).
   Real enterprise apps with DB connection pools, Kafka
   subscribers, and external calls will see different startup
   profiles and restore costs; measure each workload.

### 5. izula laptop run — 2026-12-26 (`c2c6942`)

Independent reproduction on a second host to sanity-check §1-§4. Machine:
`izula`, Intel Core i5-5250U @ 1.60 GHz (4 CPUs, Broadwell-U), 7.7 GiB RAM,
Linux 7.2.11-arch1-1.

Methodology varies from §1-§4 (smaller N: 3 end-to-end forks, 10
restore-only, 20 alive for memory) so these are workload-specific observations, not stable tail estimates.

| step | metric | value |
|---|---|---|
| `tools/java-demo/run.sh --forks 3` (end-to-end Petclinic) | restore p50 | 34.96 ms |
| | time-to-ready p50 | 53.80 ms |
| | HTTP first-byte p50 | 204.77 ms |
| | HTTP first-byte reported upper-tail value (3 samples; not a reliable p99) | 2.326 s |
| | cold warmup to READY | 70.9 s |
| | warm snapshot write | 12.58 s |
| `nanovm-jvm-bench --snapshot-at both --forks 10 --memory-mib 2048` | cold boot to READY p50 | 30.66 s |
| | warm restore-only p50 / p95 / p99 | 3.57 / 3.85 / 3.85 ms |
| | cold restore-only p50 | 2.53 ms |
| `nanovm-fork-bench --warm-pool 5 --alive 20` (unsafe-fast mode, agent initramfs, 128 MiB) | cold fork p50 / p95 / p99 | 3.21 / 7.38 / 8.40 ms |
| | warm-pool pull p50 / p99 | 21.56 µs / 4.49 ms |
| | per-fork RSS (20 alive) | 3.92 MiB (4010 KiB) |
| | per-fork PSS (20 alive) | 0.68 MiB (694 KiB) |

### Reported safe vs unsafe fork — historical Java warm snapshot (2026-12-27, izula, reported `5b62eab`)

Reported same host, 2048 MiB warm snapshot and 3 warmups + 20 measured forks. **Provenance caveat:** the recorded command uses --fork-mode and --forks 23, but the public JVM benchmark at the reported commit and reviewed main does not accept --fork-mode and counts measured forks separately from warmups. Preserve reported values as historical observations; recover raw logs and exact tested source/configuration before claiming reproduction. The engine entropy seal is not the full Java fork-hook gate.

| step | metric | value |
|---|---|---|
| Reported entropy-sealed run (exact historical invocation unresolved) | restore p50 | **16.9 ms** |
| | p95 / max | 94.4 / 94.4 ms |
| | first measured fork (warmup #1) | 892 ms |
| | G4 seal verifier exit code | 0 (sha1prng differs in every fork) |
| Reported lab-only seal-disabled run (exact invocation unresolved) | restore p50 | 2.8 ms |
| | restore max | 5.3 ms |

First HTTP 200 with the full Java fork-hook gate was not measured here. The current JVM bench has no wired HTTP endpoint by default. The Java demo probes HTTP but does not enforce the complete Java-side acknowledgment on reviewed main ([#451](https://github.com/ip888/rust-nano-vm/pull/451), [#461](https://github.com/ip888/rust-nano-vm/pull/461)).

The later 694 KiB PSS and earlier 172 KiB RSS delta use different metrics and run conditions; they should not be compared as a direct regression or generalized to warmed Java guests. Re-run both under controlled conditions.

The 204.77 ms HTTP p50 (3 samples) is a distinct application-level experiment; 2.326 s is not a reliable p99 estimate. Do not infer production readiness.

## Evaluation direction

The objective is open, self-hosted application lifecycle reuse, not a raw restore speed claim against Firecracker or other competitors. Compare equivalent workloads, cache conditions, entropy/state-refresh requirements and readiness semantics.

Internal development-branch experiments include Python and Node.js. Do not publish as public-main benchmarks until raw logs, exact commits, environment, workload, sample counts and repeatability are documented. Prefer Java integration testing as the first matched baseline against optimized test setups.

## Caveats (honest)

1. **In-memory snapshot.** `hv.snapshot(golden)` references memory
   still in the host page cache; the restore path hits that cache.
   Cold-disk restore (filesystem snapshot read back) is a separate
   benchmark not run here.
2. **1-core host.** Fork parallelism is bounded by host CPU count.
   Numbers from a many-core server would show tighter per-fork
   distribution and better speed-up at larger N.
3. **Minimal guest.** 128 MiB with only `nanovm-agent` as PID 1.
   Spring Boot / Quarkus boot slower; Petclinic end-to-end
   numbers are in **section 4** below.
4. **Variance from 100-run restore.** p99 at 3.9 ms is from one 100-
   run session. A different host / kernel / power-state (laptop
   battery vs AC) could shift the tail. Re-run the harness locally
   to recheck on your own hardware.

## Reproduction on reviewed main

Use [Java quickstart](docs/java-cold-start-quickstart.md) for preflight, prerequisites and portable tests. Real benchmarks require Linux x86_64 KVM and built guest artifacts. These are source-checked commands, not executed clean-clone acceptance results.

```sh
KERNEL_PROFILE=tiny tools/kernel/build-tiny-kernel.sh
rustup target add x86_64-unknown-linux-musl
NANOVM_INIT=agent tools/initramfs/build-initramfs.sh

# Cold-boot only. On reviewed main, boot_bench.rs uses mandatory default
# entropy sealing without configuring vsock; restore requires a code fix.
cargo run -p bench --release --features kvm --bin nanovm-boot-bench -- \
    --mode cold --runs 100

# Parallel fork bench defaults to engine entropy resealing.
cargo run -p bench --release --features kvm --bin nanovm-parallel-fork-bench -- \
    --forks 50 --runs 10

# Standalone agent benchmark requires kernel/initrd.
cargo run -p bench --release --features kvm --bin nanovm-fork-bench -- \
    --kernel tools/kernel/cache/bzImage \
    --initrd tools/initramfs/cache/initramfs-agent.cpio \
    --fork-mode safe --forks 100
```

### Spring Petclinic reference evaluation

```sh
tools/java-demo/run.sh --forks 3
# Separate JVM benchmark, no --fork-mode flag.
cargo run --locked -p bench --release --features kvm --bin nanovm-jvm-bench -- \
    --kernel tools/kernel/cache/bzImage-jvm \
    --initramfs tools/java-rootfs/cache/initramfs.cpio.gz \
    --memory-mib 2048 --snapshot-at warm --forks 20 --warmup 3
```

The Java demo builds prerequisites and probes each fork's HTTP response. Exit zero and HTTP 200 from each requested fork are necessary for the smoke test. Reviewed main does not yet enforce the full Java fork-hook acknowledgment. Retain logs and report failures/skipped tests explicitly.
