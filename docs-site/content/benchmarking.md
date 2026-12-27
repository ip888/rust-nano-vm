# Benchmarking

The authoritative numbers, methodology, hardware and raw harness
output live in
[`BENCHMARKS.md`](https://github.com/ip888/Rust-nano-vm/blob/main/BENCHMARKS.md).
This page summarises what to run and where to read.

## Headline

Spring Petclinic end-to-end, Spring Boot 3.x + JDK 21 + ZGC in a 2 GiB
guest, on an Intel Broadwell @ 1.6 GHz (2015-era laptop, 1 vCPU):

- Fresh boot of the same workload: **~67 s** (2.6 s kernel + 32 s
  Spring init + 30 s JIT warmup).
- Warm-snapshot restore, 20 forks after 3-fork warmup discard:
  - min 2.38 ms, p50 3.37 ms, p95 3.60 ms, p99 3.64 ms, mean 2.99 ms
  - failures 0/20
- **Time-to-ready speed-up (p50): ~20 000×.**

Variance is tight: p99 is 8 % above p50. Cold snapshot restore mean is
30.4 s on the current harness **because the cold snapshot is captured
pre-JIT** — a fork from it has to redo the 30 s warmup loop before
the guest signals ready; the fork itself still costs 2–7 ms.

## Harnesses

Bins under `crates/bench/`:

- `nanovm-boot-bench` — cold boot vs snapshot restore, side by side.
- `nanovm-fork-bench` — the sequential snapshot/fork data plane.
  Defaults to `--fork-mode unsafe-fast` (seal off, raw `restore()`
  latency); pass `--fork-mode safe` for production-path numbers.
  Safe mode needs an initramfs that carries `nanovm-agent` (the
  bench's own `agent-initramfs.cpio.gz` is enough); without it the
  fork hangs waiting for the entropy reseed.
- `nanovm-parallel-fork-bench` — N concurrent restores from one warm
  snapshot via `std::thread::spawn`.
- `nanovm-jvm-bench` — Petclinic snapshot/fork (warm, cold, or both).
- `nanovm-java-demo` — Petclinic demo helper.

The `api-bench` crate adds control-plane HTTP benchmarks.

## Running on your hardware

All KVM-backed bins require `/dev/kvm` and must be built with
`--features kvm`:

```sh
# Cold boot vs restore, 20 runs each, side-by-side.
cargo run --release -p bench --features kvm --bin nanovm-boot-bench -- \
    --mode both --runs 20

# N parallel restores from one warm snapshot.
cargo run --release -p bench --features kvm --bin nanovm-parallel-fork-bench -- \
    --forks 50

# Petclinic warm snapshot/fork.
cargo run --release -p bench --features kvm --bin nanovm-jvm-bench
```

Treat the Broadwell numbers as the **floor**. Modern Xeon / Ryzen
hosts run faster, especially under parallelism — more vCPUs mean more
forks in flight at the cost of per-fork memory bandwidth.
