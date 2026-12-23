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

- `crates/bench/src/bin/` — kernel cold-boot, snapshot restore, and
  parallel fork-many (tinyconfig guest).
- `crates/api-bench/` — control-plane HTTP benchmarks.
- `scripts/` and `benchmarks/` in the repo hold the Petclinic
  JVM-profile harness.

## Running on your hardware

```sh
# Tinyconfig guest, 100 cold and 100 restore runs, plus fork-many.
cargo run --release -p bench --bin boot-bench -- --runs 100
cargo run --release -p bench --bin restore-bench -- --runs 100
cargo run --release -p bench --bin fork-many -- --count 50
```

Treat the Broadwell numbers as the **floor**. Modern Xeon / Ryzen
hosts run faster, especially under parallelism — more vCPUs mean more
forks in flight at the cost of per-fork memory bandwidth.
