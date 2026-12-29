# Benchmarks

NanoVM is a developer preview. A warm VM restore, a successful application
request and the memory cost of a live copy answer different questions.
Use the [Java quickstart](docs/java-cold-start-quickstart.md) for a local
evaluation. Record the exact source revision and count unsuccessful runs.

## Spring Petclinic on Intel KVM

The [December 28 acceptance record](docs/intel-kvm-acceptance.md) covers
one run of [`89117be8b93be29e9a7ec2c99ca4764d14f76bd9`](https://github.com/ip888/rust-nano-vm/commit/89117be8b93be29e9a7ec2c99ca4764d14f76bd9)
on a shared i5-5250U laptop with 7.7 GiB RAM and swap in use. Each guest
had one vCPU, 2048 MiB, Oracle JDK 21 and in-memory H2. Compilation and
packaging are outside these timings.

From just before VM creation, the first successful readiness probe took
69.855 s and the first successful application probe took 69.881 s. The
demo then changed and checked H2 state. Capturing the warm snapshot took
35.645 s. Three copies were restored in order from that snapshot while
earlier copies remained live.

| Copy | Restore including Java acknowledgment | Readiness HTTP 200 | Petclinic HTTP 200 |
|---|---:|---:|---:|
| First | 25.263 s | 25.343 s | 31.490 s |
| Second | 0.798 s | 0.810 s | 1.158 s |
| Third | 0.190 s | 0.207 s | 0.347 s |

Each row starts its clock just before that copy's restore. The columns
overlap. Restore includes worker launch and reseeding. The two HTTP
timers end at the first byte of a response validated as HTTP 200, first
on `:8081/nanovm-ready` and then on `:8080/vets.html`. The readiness file
was inherited. The demo separately checked each acknowledgment, H2 write
isolation and cleanup. See the [timing excerpts and hashes](docs/intel-kvm-acceptance.txt).

The first restore took much longer than the later ones. Three observations
on one shared host cannot establish a typical latency, tail percentile or
scaling limit. Repeat the full flow on the intended host.

### Separate December 28 retry on integrated main

The integrated revision
[`a6261b7f8e3d9cd72ccf7ddb748218a8904f3109`](https://github.com/ip888/rust-nano-vm/commit/a6261b7f8e3d9cd72ccf7ddb748218a8904f3109)
was tested separately with Petclinic on the same laptop. The third copy exceeded the application probe
deadline. A retry used the same artifacts, checks and deadlines. The
initial application HTTP 200 took 67.833 s from VM creation. Capturing
the warm snapshot took 36.370 s. From each restore start to the first
byte of a validated application HTTP 200, the three observations were
47.248 s, 3.048 s and 229.712 ms, in order.

This retry used the direct fleet demo. Keep it separate from the earlier
run above and from control-plane API measurements. The
[first-fork investigation](tools/java-demo/first-fork.md#reproduction)
explains why the available host telemetry cannot establish the cause of
the timeout.

## Comparing measurements

| Question | What to measure |
|---|---|
| When can the application serve a request? | Time through a successful application response, including any required state refresh. Report initial startup and each restore separately. |
| How long does the engine take to restore a VM? | Wall time around `hv.restore()` with the exact entropy and hook settings. Record pool hits and misses separately. |
| How much memory does a copy use? | Workload, live VM count, resident memory (RSS) and proportional memory (PSS), including the measurement boundary. RSS counts shared pages in each process. PSS divides them among the processes sharing them. |
| Does reuse save time in CI? | Compare the same tests with and without reuse, including preparation, snapshot creation, failed attempts and teardown. |

## Earlier reports

The [October and November archive](https://github.com/ip888/rust-nano-vm/blob/f0bdf7aacc8ab103d5966285e988658472c5d613/BENCHMARKS.md#results)
records agent boot, parallel forks and direct JVM restores. The reports
in [#285](https://github.com/ip888/rust-nano-vm/pull/285),
[#291](https://github.com/ip888/rust-nano-vm/pull/291) and
[#310](https://github.com/ip888/rust-nano-vm/pull/310) do not identify
the exact tested source commits. A PR head alone cannot establish which
binary ran. Those figures remain in the archive for provenance.

### December 26 laptop run

The reported revision was `c2c6942605cd6c2edc8705f3221e680538124ff6`. The host was
`izula`, Intel Core i5-5250U @ 1.60 GHz (4 CPUs, Broadwell-U), 7.7 GiB RAM,
Linux 7.2.11-arch1-1.

The report covers three end-to-end forks, ten restore-only samples and
twenty simultaneous guests for the agent memory test. Percentiles below
are historical sample summaries. The agent rows used an unsafe mode
that disables the entropy seal. Do not use them to estimate JVM density
or the cost of an application with restore hooks.

| step | metric | value |
|---|---|---|
| `tools/java-demo/run.sh --forks 3` (end-to-end Petclinic) | restore p50 | 34.96 ms |
| | time-to-ready p50 | 53.80 ms |
| | elapsed through successful application status parsing, p50 | 204.77 ms |
| | largest reported application timer (three samples) | 2.326 s |
| | initial startup through the first application probe | 70.9 s |
| | warm snapshot write | 12.58 s |
| `nanovm-jvm-bench --snapshot-at both --forks 10 --memory-mib 2048` | cold snapshot restore through guest READY, p50 | 30.66 s |
| | warm restore-only p50 / p95 / p99 | 3.57 / 3.85 / 3.85 ms |
| | cold restore-only p50 | 2.53 ms |
| `nanovm-fork-bench --warm-pool 5 --alive 20` (unsafe-fast mode, agent initramfs, 128 MiB) | cold fork p50 / p95 / p99 | 3.21 / 7.38 / 8.40 ms |
| | warm-pool pull p50 / p99 | 21.56 µs / 4.49 ms |
| | per-fork RSS (20 alive) | 3.92 MiB (4010 KiB) |
| | per-fork PSS (20 alive) | 0.68 MiB (694 KiB) |

At [c2c6942](https://github.com/ip888/rust-nano-vm/blob/c2c6942605cd6c2edc8705f3221e680538124ff6/crates/bench/src/bin/java_demo.rs#L321-L333) the demo sampled elapsed time on return from the successful HTTP probe, after parsing the status line. Its `http_first_byte` label was imprecise. Three observations do not support a tail-latency claim. The [cold JVM timer](https://github.com/ip888/rust-nano-vm/blob/c2c6942605cd6c2edc8705f3221e680538124ff6/crates/bench/src/bin/jvm_bench.rs#L373-L392) begins at restore from a cold snapshot. It excludes the initial boot. The PSS observation is specific to the agent workload and live-copy count above.

### December 27 provenance correction

[PR #442](https://github.com/ip888/rust-nano-vm/pull/442) reported 23 total iterations, including three discarded warmups. The recorded JVM command used `--forks 23 --warmup 3 --fork-mode safe`. It cannot run as written on [5b62eab](https://github.com/ip888/rust-nano-vm/blob/5b62eab8f8142282672bbe72de737db4a288be00/crates/bench/src/bin/jvm_bench.rs#L139-L151).

- Only [the agent benchmark](https://github.com/ip888/rust-nano-vm/blob/5b62eab8f8142282672bbe72de737db4a288be00/crates/bench/src/main.rs#L77-L82) accepted `--fork-mode`. The JVM harness used vsock with the default entropy seal. It lacked the later Java acknowledgment gate.
- Removing the invalid flag would request **26** restores, including three warmups. For 23 total restores the JVM flags are `--forks 20 --warmup 3`. This reconstructs the intended count only.
- The original raw timing logs and exact invocation could not be established. The historical safe/unsafe comparison and conflicting first-fork label are withdrawn from the results. No JVM HTTP timing can be inferred from that experiment.

## Evaluation scope

Compare equivalent workloads, cache conditions, entropy requirements,
state refresh and readiness criteria. The Python and Node.js catalogue
examples exercise functionality. Publishing comparable performance
results requires their own revisions, raw logs and repeat runs.

## Reproduction

Use [Java quickstart](docs/java-cold-start-quickstart.md) for preflight, prerequisites and portable tests. Real benchmarks require Linux x86_64 KVM and built guest artifacts. The acceptance record identifies which commands were actually run.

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
    --memory-mib 2048 --snapshot-at warm --forks 20 --warmup 3 --progress-every 1
```

The Java demo builds prerequisites and probes each fork's HTTP response. Exit zero and HTTP 200 from each requested fork are necessary for the smoke test. The reference flow also requires matching Java hook acknowledgments and checks H2 isolation. Retain logs and report failures/skipped tests explicitly.
