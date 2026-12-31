# First-fork cost on Intel KVM

**Keep #452 in draft.** Across three alternating pairs, adding
`fdatasync` did not demonstrate lower end-to-end cost. Median first
restore fell from 5.142 to 3.362 s, while median capture rose from 13.088
to 16.267 s. Median capture to first application response rose from
19.069 to 22.231 s. Estimated capture through teardown for three copies
was 25.063 s on main (20.295–39.051) and 25.288 s with sync
(22.977–37.703). Full process medians were 92.357 and 89.903 s, including
variable golden startup. These are separate sample medians. The observations
are consistent with moving some cost into capture. They cannot isolate
the causal effect of writeback or predict tail latency.

All six comparable runs exited 0. Each passed the unchanged entropy seal,
Java hook, three distinct matching acknowledgments, readiness and
application HTTP 200, inherited and independently edited H2 state,
unchanged golden state and teardown. No host OOM events or new guest RCU
stalls were observed. The earlier 20 s application timeout did not recur.
Its cause remains open.

The first hook interval was the largest measured worker phase on both
paths. B3 still spent 8.477 s there after 2.047 s in sync. A3 had the
highest full memory pressure of the completed trials and slow later
copies too. The worker spans include scheduling and I/O waits. The next
diagnostic step is to time guest hook execution separately from host waits
on a machine with more headroom, keeping the same HTTP and state checks.

## All attempts in launch order

A1 was stopped for host safety. A full memory PSI avg10 sample reached
51.66% during capture. The demo handled SIGTERM after the snapshot finished,
then cleaned up (demo exit 1, recorder exit 2). No fork started. Moving an
inactive 1.3 GiB build cache from tmpfs to disk freed RAM before the six
alternating trials. A1 remains in the tables and is excluded from the
comparison. The experiment did not try to recreate that pressure.

B3 logged a TCP handshake timeout early in boot. Proxy refusals and resets
also appear in the logs. Distinguish individual connection attempts from a
failed HTTP gate. A probe must read a valid 200 status before its deadline.

### How to read the measurements

Seconds, rounded to milliseconds. Warm hits are successful requests during
the timed JIT warmup. Golden ready, golden HTTP and pre-capture time start
at boot. Pre includes the H2 edit. Capture includes sync for B. First is
capture plus first fork to validated HTTP, excluding a small gap between
timers. Third, state and net are estimates for the original binaries. Subtract
pre from the recorder's elapsed time at the third HTTP log line, the final H2
confirmation and process exit respectively. These estimates include process
startup and log observation overhead. Wall covers demo launch through exit,
excluding artifact hashing. The new demo reports internal monotonic intervals
directly. A dash denotes an unmeasured or inapplicable value.

Each restore, readiness and HTTP triple starts at that fork's restore call.
Both probes require HTTP 200. The readiness file predates capture. The
application response exercises the restored JVM. Reseed and Java hook
intervals are worker phase deltas within restore. Faults and reads cover
the first worker's restore span, including its vCPU thread.

RAM, disk and swap show starting and minimum available MiB. Swap traffic
and paging are MiB from Linux counters (4 KiB swap pages). Peak is the
highest sampled 10-second full memory pressure percentage. Full memory
and I/O percentages are changes in full PSI stall time divided by elapsed
time. These counters include unrelated host activity. Host samples about
one second apart can miss short spikes.

| Run | Warm hits | Golden ready | Golden HTTP | Pre | Capture | Sync | First | Third | State | Net | Wall |
|---|---|---|---|---|---|---|---|---|---|---|---|
| A1 | 556 | 69.088 | 69.141 | 69.914 | 58.938 | — | — | — | — | — | 129.443 |
| B1 | 712 | 64.749 | 64.766 | 65.423 | 15.789 | 0.387 | 20.871 | 21.754 | 22.152 | 22.977 | 88.400 |
| A2 | 848 | 64.708 | 64.726 | 65.404 | 13.088 | — | 17.635 | 19.022 | 19.551 | 20.295 | 85.699 |
| B2 | 936 | 63.681 | 63.701 | 64.615 | 19.043 | 0.276 | 22.231 | 23.216 | 23.932 | 25.288 | 89.903 |
| A3 | 592 | 64.676 | 64.690 | 65.293 | 18.676 | — | 25.991 | 34.875 | 36.987 | 39.051 | 104.344 |
| B3 | 876 | 65.908 | 65.922 | 66.631 | 16.267 | 2.047 | 31.563 | 36.110 | 36.534 | 37.703 | 104.334 |
| A4 | 828 | 66.708 | 66.722 | 67.293 | 12.652 | — | 19.069 | 22.910 | 23.670 | 25.063 | 92.357 |

| Run | Restore / ready / HTTP 1 | Restore / ready / HTTP 2 | Restore / ready / HTTP 3 |
|---|---|---|---|
| A1 | — | — | — |
| B1 | 3.362 / 3.391 / 5.081 | 0.142 / 0.156 / 0.265 | 0.112 / 0.125 / 0.236 |
| A2 | 3.309 / 3.336 / 4.548 | 0.363 / 0.434 / 0.703 | 0.105 / 0.122 / 0.247 |
| B2 | 1.862 / 1.887 / 3.188 | 0.196 / 0.209 / 0.318 | 0.180 / 0.194 / 0.361 |
| A3 | 5.815 / 5.995 / 7.315 | 1.926 / 1.958 / 3.769 | 1.696 / 1.717 / 3.980 |
| B3 | 10.775 / 11.276 / 15.296 | 1.179 / 1.185 / 2.799 | 0.337 / 0.348 / 0.679 |
| A4 | 5.142 / 5.424 / 6.417 | 1.104 / 1.124 / 1.931 | 0.564 / 0.584 / 0.955 |

| Run | Reseed 1 / 2 / 3 | Hook 1 / 2 / 3 | First major / minor faults | First read MiB |
|---|---|---|---|---|
| A1 | — | — | — | — |
| B1 | 0.152 / 0.028 / 0.021 | 3.153 / 0.071 / 0.062 | 241 / 4416 | 199.117 |
| A2 | 0.318 / 0.093 / 0.025 | 2.462 / 0.221 / 0.051 | 252 / 6523 | 212.730 |
| B2 | 0.270 / 0.045 / 0.044 | 1.544 / 0.114 / 0.104 | 214 / 8004 | 172.223 |
| A3 | 0.788 / 0.098 / 0.102 | 4.691 / 1.759 / 1.435 | 270 / 14897 | 221.477 |
| B3 | 2.137 / 0.249 / 0.080 | 8.477 / 0.861 / 0.230 | 347 / 10343 | 293.930 |
| A4 | 0.323 / 0.162 / 0.155 | 4.414 / 0.870 / 0.335 | 278 / 11290 | 215.074 |

| Run | RAM | Disk | Swap | Swap in / out | Peak | Full memory / IO % | Major faults | Paging in / out |
|---|---|---|---|---|---|---|---|---|
| A1 | 1728 / 554 | 3144 / 2872 | 8014 / 6568 | 1313 / 3102 | 51.660 | 23.820 / 22.740 | 341246 | 3500 / 3697 |
| B1 | 2863 / 1204 | 2709 / 2311 | 8111 / 7699 | 348 / 779 | 14.750 | 4.490 / 8.190 | 90059 | 1163 / 1332 |
| A2 | 2783 / 1183 | 2702 / 2299 | 8044 / 7672 | 294 / 683 | 14.090 | 3.950 / 7.380 | 76836 | 731 / 1202 |
| B2 | 2566 / 1149 | 2702 / 2317 | 8215 / 7325 | 317 / 1215 | 23.840 | 7.190 / 8.320 | 82463 | 1153 / 1766 |
| A3 | 2655 / 936 | 2702 / 2288 | 8282 / 7515 | 747 / 1416 | 34.900 | 9.060 / 13.860 | 193541 | 3040 / 2052 |
| B3 | 2821 / 952 | 2701 / 2281 | 8239 / 7425 | 625 / 1401 | 22.670 | 6.730 / 10.080 | 162401 | 2604 / 2063 |
| A4 | 2838 / 1115 | 2701 / 2294 | 8034 / 7367 | 285 / 921 | 21.400 | 5.340 / 7.180 | 74302 | 1308 / 1481 |

## Reproduction

This is a warm developer-preview diagnosis on one laptop, 2026-12-28.
The earlier acceptance failure on main reached the third application
probe, then exceeded 20 seconds. Its retry passed with a 36.370 s capture
and a 47.248 s first fork to HTTP. A guest RCU timer warning (3,632
jiffies at CONFIG_HZ_100, about 36.32 s) coincided with the pause on the retry. Those runs lacked matching
host telemetry. They are historical context only. A pause can delay guest
timers, and the warning alone cannot identify the cause of an HTTP timeout.

The comparison used an Intel Core i5-5250U (2 cores, 4 threads), Linux
7.2.11-arch1-1, 7,835 MiB RAM, 15,673 MiB swap (zram plus disk), and
zstd-compressed Btrfs on NVMe under `/var/tmp`. Rust 1.100.1 release builds.
Real KVM, one vCPU and 2,048 MiB per VM, Linux 6.12 guest, Oracle JDK
21.0.5 with ZGC, Petclinic `500158f732419217507c7656904b8e6aa1bcc0d6`,
smoltcp and disposable H2. The 30 s warmup is included in golden readiness.
No cache drops, synthetic pressure, swap changes, pre-fork sleeps or
concurrent launches. Keep the sequential gate with all three copies live.
A concurrent launch would change peak demand on this memory-limited host.

A uses main `a6261b7f8e3d9cd72ccf7ddb748218a8904f3109`.
B changes only the worker using [draft #452](https://github.com/ip888/rust-nano-vm/pull/452)
at `232ea44c8797c628d276f7fad3be4f457a3edbbe` cherry-picked onto A.
Local commit `81a397f4bd26b54558075e1dbb0bbe4393bc6f71`,
tree `0cdbd5eff0d02e3489031baf571d93f666341db5`. A fresh cherry-pick
can have a different committer timestamp. Compare the tree.

Use the [recorder](README.md#diagnose-a-slow-first-fork) from this change.
In a clean worktree of A with the pinned demo already built, and fresh
paths for B and results, run the following commands. The subshell
prepares B. Run each measurement separately, stopping on any failure.
Before each launch allow the host to settle (at least 25 s between runs,
10-second full memory and I/O pressure both below 5%). Inspect available
memory and disk again after each run. The recorder used for the original
comparison predates the final signal handling and initial timestamp cleanup.

```sh
# Set RECORDER to the absolute path to tools/java-demo/measure.py.
git fetch origin refs/pull/452/head
git worktree add --detach ../sync-worker a6261b7f8e3d9cd72ccf7ddb748218a8904f3109
(
  set -e
  cd ../sync-worker
  git cherry-pick -x 232ea44c8797c628d276f7fad3be4f457a3edbbe
  git rev-parse 'HEAD^{tree}'
  cargo build --release --locked --features kvm,virtio-net-smoltcp \
    -p nanovm-vmm-child --bin nanovm-vmm-child
)
# Repeat this pair with fresh names for each trial.
python3 "$RECORDER" B1 --worker ../sync-worker/target/release/nanovm-vmm-child
# Wait for headroom and check cleanup before running A.
python3 "$RECORDER" A2 --worker target/release/nanovm-vmm-child
```

Recorded SHA-256 hashes for the comparison inputs follow.

```text
3f478163f19deba64345d58ca3d8767b915341f9b2d0423fbd371f088761001e  bzImage-jvm
28ba05841e0e9d08b1701d1341bec698c3804f52dc054bd1e08c4acdcf57f7e7  initramfs.cpio.gz
0cf1d6c299da122d7b67602c892f5f716714c001e958ac88510f6f2e7c92d621  demo
825628f7ec8c7bf1f8d8664c3bfd40b12108ccd92c3db17128c87d6c629d6239  jailer
e7e6f5600d546b97799a9073599998ff8b89c64e1d5d841a1fde7a6aac6ffdeb  worker A
bd3e38bf7dcb09c9407418767fcf732ba4d2525e0dfe63286f96e68c001e32cb  worker B
```
