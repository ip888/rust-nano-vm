# Petclinic capture on Intel KVM, 31 December 2026

**Blocked before restore.** One guarded trial of the recorder and demo at
`4a854eac7e18814820809f3c4722d475c11917ca` used the verified Linux x86-64
v0.0.4-rc2 binaries. The source checkout supplies the demo, not a rebuilt
VMM. Intel i5-5250U, Linux 7.2.11-arch1-1, 7835 MiB RAM, 15673 MiB swap,
Btrfs, 4096-byte pages, one 2048 MiB Petclinic golden guest.

Recorded invocation with private paths abbreviated. The external supervisor
serialized launches and interrupted the recorder at full memory PSI avg10
of 12%. Keep that protection when investigating on a constrained host.
The recorder alone has different thresholds.

```sh
python3 -B -u tools/java-demo/measure.py "$fresh" --pace-forks \
  --api-server "$pkg/nanovm-control-plane" --worker "$pkg/nanovm-vmm-child" \
  --jailer "$pkg/nanovm-jailer" --kernel "$kernel" --initramfs "$initramfs"
```

| Input | SHA-256 |
|---|---|
| Kernel | `3f478163f19deba64345d58ca3d8767b915341f9b2d0423fbd371f088761001e` |
| Initramfs | `28ba05841e0e9d08b1701d1341bec698c3804f52dc054bd1e08c4acdcf57f7e7` |

From demo launch the recorder observed VM start acknowledgment at 2.216 s,
readiness HTTP 200 at 64.987 s, application HTTP 200 at 65.003 s and H2
seed confirmation at 65.600 s. No successful snapshot response, fork,
Java acknowledgment or restored state result. The outer guard started at
3166 MiB available and 0.13% full memory PSI avg10. It stopped the trial
at 79.743 s on its own clock at 12.23% with 1956 MiB available. The recorder
also sampled pressure during shutdown. Demo exit −2, wrapper exit 1,
DELETE 204, empty inventory, clean teardown at 84.520 s on the recorder
clock. No process held KVM afterward.

## Compare the saved traces

P1 and P2 are earlier successful paced runs. C1 and C2 used a local
integration tree identical to the main tree `0a792355030c011e50089d697de36c003f316102`.
M1 and M2 are the previous main attempt and today's single attempt.
All six cleaned up with zero increase in host OOM kills. Times include
teardown. The earlier runs are observations under different host loads.

| Run | Exit | Wall s | Min available MiB | Peak tree RSS / PSS MiB | Full PSI memory / IO % | Swap in / out MiB | Page in / out MiB | Peak dirty / writeback MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| P1 | 0 | 96.08 | 1502 | 2571 / 2004 | 2.00 / 28.25 | 99 / 28 | 531 / 591 | 141 / 221 |
| P2 | 0 | 100.80 | 1342 | 2557 / 2003 | 4.24 / 26.62 | 33 / 97 | 515 / 640 | 75 / 206 |
| C1 | −2 | 107.86 | 1265 | 1872 / 1844 | 17.14 / 26.56 | 58 / 617 | 592 / 1193 | 76 / 160 |
| C2 | −2 | 96.35 | 1278 | 1968 / 1941 | 18.09 / 29.38 | 220 / 349 | 636 / 936 | 60 / 209 |
| M1 | −2 | 80.81 | 1399 | 1660 / 1636 | 12.09 / 29.70 | 23 / 241 | 193 / 866 | 39 / 151 |
| M2 | −2 | 84.52 | 1553 | 1674 / 1653 | 16.87 / 29.61 | 132 / 705 | 511 / 1311 | 61 / 212 |

Tree peaks are independent supervisor samples up to exit or interruption.
RSS counts shared mappings repeatedly. PSS apportions them. Other values
are machine-wide recorder samples through cleanup, including unrelated
activity. PSI columns are peak full avg10. Swap uses changes in pswpin/out
times page size. Page traffic uses pgpgin/out in KiB. These counters overlap
and cannot identify physical writes by one process.

In the 65–80 s window around capture, P1 and P2 completed snapshots in
13.530 and 11.706 s and the host swapped out 3 and 5 MiB. M1 and M2
already saw 196 and 349 MiB swapped out by the last samples in that window
at 68.49 and 77.02 s. Sampling gaps and early stops limit comparison.
C1 and C2 completed capture in 13.355 and 14.219 s before later failure.
I/O pressure also peaked high on successes. Neither starting free memory
nor process RSS alone predicts a safe run here.

The [x86 boot path](../crates/vm-kvm/src/x86_64/mod.rs) creates a guest
memory range. [dump_memory](../crates/vm-kvm/src/lib.rs) reads the whole
range through a reusable 1 MiB buffer and writes a padded header and 2048
MiB of data through buffered file I/O. Touching guest pages alongside
dirty cache and writeback can create pressure even with a small copy buffer.
Private file-backed restore mappings and pre-fork waits come later.
The traces cannot attribute stalls to a particular allocation. On a host
with more headroom, sample anonymous memory, file cache, reclaim and worker
phase intervals across capture before considering changes to the write path.

## Keep [#452](https://github.com/ip888/rust-nano-vm/pull/452) in draft

Rework before considering a merge. The draft adds sync_data after the
copy loop, so it cannot bound memory during that loop. [Historical alternating pairs](../tools/java-demo/first-fork.md)
used A at `a6261b7f8e3d9cd72ccf7ddb748218a8904f3109` and B with
`232ea44c8797c628d276f7fad3be4f457a3edbbe` applied to A, worker tree
`0cdbd5eff0d02e3489031baf571d93f666341db5`. Exclude the initial safety
abort A1 and the separate later control. Each of these six completed all
three restores, hook, HTTP, state and cleanup checks.

| Pair in launch order | Capture + first restore A / B, s | Capture through first HTTP A / B, s |
|---|---:|---:|
| B1 then A2 | 16.397 / 19.151 | 17.635 / 20.871 |
| B2 then A3 | 24.491 / 20.906 | 25.991 / 22.231 |
| B3 then A4 | 17.794 / 27.042 | 19.069 / 31.563 |

Sum each run's recorded intervals before taking medians. Median first
restore fell from 5.142 to 3.362 s while capture rose from 13.088 to
16.267 s. Combined medians rose from 17.794 to 20.906 s and through first
HTTP from 19.069 to 22.231 s. Estimated capture through three copies and
cleanup was 25.063 vs 25.288 s. Full wall including variable golden startup
was 92.357 vs 89.903 s. Three pairs give no reliable evidence of a net
benefit. Retest any revised approach against current source with separate
guest hook and host wait timings and the same state checks.

See [paired Go and Rust capture trials](capture-2026-12-31/README.md) for the smaller Intel workloads. The Java gate remains open.
