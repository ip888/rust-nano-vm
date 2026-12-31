# Static workload checks on Intel KVM, December 30, 2026

Developer preview at [3e0748b45bbc833377da9fe3b513208aafc85334](https://github.com/ip888/rust-nano-vm/commit/3e0748b45bbc833377da9fe3b513208aafc85334).
This is a functional check with small timing samples on a shared laptop.
Use the [QuickStart](static-quickstart.md) to test your own workload.

## What the tests verified

A Go HTTP service and a Rust musl worker each loaded a fixture, kept a
random startup marker and started with a zero counter. Three sequential
children per demo inherited the marker, had distinct fork IDs and produced
fresh random values. Each child independently returned counts one and two.
Go closed accepted connections before capture. Rust acknowledged each fork
ID before accepting jobs. The runner checked the non-root process, removed
the VMs and snapshot and verified empty inventory. These checks cover local
state. They cannot establish external transaction safety or tenant isolation.

The host had an Intel i5-5250U, two cores, four threads, 7,835 MiB RAM,
Linux 7.2.11-arch1-1 and KVM API 12. Each guest used one vCPU, 192 MiB
and the Linux 6.12 OCI kernel profile. Tool versions were Rust 1.100.1,
Go 1.27.5, Python 3.15.2 and Docker Engine 29.9.2. The clean debug runtime
and guest kernel built for the preceding revision were reused after
checking the source and artifact hashes. The private kernel build took
814.101 s and runtime preparation 187.263 s including the download and checks.

| Input | SHA-256 |
|---|---|
| Guest kernel | `36ff174a0fea4cdf5782bc3cc5b058d1b02657db21b829b0ff3cfe5c5c9907fc` |
| Agent | `5caf6a464b6a3c6eeca3bfb897af9d778420c00fd54960c15cafd24c8b837efa` |
| Go archive | `45ba0e8c84080795c1edc641b83c1790955ad25548af2b670e658247dfe41b39` |
| Rust archive | `a93aa18047edd0f8cb3fbbf6211a8ce5fb246bc40ff073df2601b52a0253636a` |

## Three sequential restores

One run per workload, **milliseconds**, in execution order. Parent readiness
starts immediately before the warm setup checks. Snapshot measures its API
call alone. Each child starts a new timer just before the fork request.
The fork API, readiness and first result columns are elapsed readings on
that same timer. Do not add them. Readiness includes identity and clock
handling, then HTTP 200 for Go or the acknowledgment and ready file for
Rust. The first result includes a separate application operation.

| Demo | Pack | Parent ready | Snapshot | Fork API | Ready | First result |
|---|---:|---:|---:|---|---|---|
| Go | 410.577 | 1830.671 | 208.591 | 49.876 / 53.447 / 47.125 | 78.088 / 80.207 / 72.898 | 94.198 / 99.024 / 91.120 |
| Rust | 207.479 | 1809.042 | 197.484 | 46.759 / 49.702 / 58.683 | 65.634 / 67.081 / 76.638 | 132.078 / 133.072 / 140.989 |

Worker restore spans alone were 20.130 / 24.708 / 18.489 ms for Go
and 19.816 / 22.176 / 26.583 ms for Rust. Child delete calls took
26.613 / 18.677 / 13.338 ms and 13.458 / 14.378 / 15.088 ms respectively.
Elapsed time from starting the private server through teardown was 3.578 s
and 3.092 s. These totals exclude packing and compilation.

## When did the snapshot pay for itself?

Run `tools/demo/static-demo.sh LANG "$work/runtime" "$work/paired-LANG" --compare`
once for each language, substituting `go` and `rust` for LANG.
One paired observation per size, with cold first at one case and warm
first at three. Each case includes readiness, two operations, sampling and
cleanup. Snapshot totals include the original boot, warmup, snapshot and
deletion. Both paths start with the same prebuilt archive and a running
private server. Common preparation is excluded.

| Demo | Cases | Fresh KVM boots (s) | Snapshot batch (s) |
|---|---:|---:|---:|
| Go | 1 | 1.880762 | 2.583946 |
| Go | 3 | 5.740527 | 2.893950 |
| Rust | 1 | 1.913117 | 2.307508 |
| Rust | 3 | 5.709877 | 2.766497 |

Both snapshot batches took longer at one case. Three was the first tested
size where they finished sooner. Two was unmeasured. The sample cannot
predict a general break-even point or a change to a runner bill.

## Process and container controls

Run `python3 -B tools/demo/static_baseline.py LANG --docker` separately.
Three fresh processes, three launches of a prebuilt local scratch image,
then one resident container serving three cases with counter resets.
Each case uses the same fixture and two operations. Go drives loopback
HTTP. Rust uses stdio instead of guest file polling. Timings include
the respective launch mechanisms. Container launch includes the Docker CLI.

| Demo | Fresh process ready (ms) | Fresh container ready (ms) | Resident startup (ms) | Resident work per case (ms) |
|---|---|---|---:|---|
| Go | 4.418 / 3.211 / 3.042 | 3197.629 / 1066.470 / 1593.468 | 1018.105 | 1.832 / 2.494 / 1.997 |
| Rust | 0.692 / 0.480 / 0.591 | 2324.642 / 1526.938 / 984.587 | 1034.268 | 0.868 / 0.672 / 0.636 |

A resident reset shares process state. A new process or container shares
the host kernel. A KVM fork resumes a guest kernel. Use the fastest option
meeting the required isolation contract. These samples provide no evidence
that a VM is preferable for workloads that only need a counter reset.

## Memory and limits

After the two operations the runner sampled Linux smaps_rollup.
Ranges below are **RSS / PSS in KiB**. The KVM numbers cover the Python
runner and its current descendants, including the VM workers. Process
and container numbers cover only the application. They exclude the
Docker daemon, client and the benchmark harness. Samples are neither
peak memory nor marginal memory per clone.

| Demo | Three restored guests, sampled sequentially | Fresh processes | Fresh containers | Resident container |
|---|---|---|---|---|
| Go | 84920–85072 / 65028–65174 | 7484–7624 / 7472–7612 | 7096–7144 / 7084–7132 | 7220 / 7208 |
| Rust | 76448–76796 / 56731–57036 | 384–388 / 384–388 | 388–392 / 388–392 | 392 / 392 |

Across the eight revised demo, packing, comparison and control stages,
sampled available RAM stayed at or above 2,382 MiB, peak full memory
PSI avg10 was 2.35 and the OOM counter was unchanged. In a separate
earlier run, doctor refused to start the Python regression with 290 MiB
available. After resources recovered, Python and Node.js both passed,
including newly packed images. This laptop has a world-writable KVM
device and no visible cgroup v2 memory ceiling. No host settings were
changed. Do not infer production hardening from this run.

## Failure and cancellation checks

With a missing application acknowledgment the runner timed out and removed
the child, parent and snapshot. Sending SIGTERM during a separate live
trial also left empty snapshot and IPC directories. A Docker interruption
test exposed a race with automatic container removal at the measured
revision. One temporary image tag required cleanup. The
[follow-up fix](https://github.com/ip888/rust-nano-vm/commit/b1732b6d94c5eb31fca4248c1e1ec363c8249ba0)
waits for removal. Both forced Docker CLI exit and interruption of the
client then left no matching container or image tag. This change affects
the comparison harness only. The timing tables above retain the revision
where the measurements were taken.
