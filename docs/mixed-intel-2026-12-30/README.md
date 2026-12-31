# Mixed jobs and invoice stages on Intel KVM

December 30, 2026 · Developer preview · One observation per configuration

**50 jobs, four templates, one running guest at a time.** On a shared
Intel laptop, a queue of 20 Go HTTP quotes, 20 Rust document totals,
five Python SQLite lookups and five Node.js index lookups completed in
50 fresh KVM forks. Each application had its own warmed snapshot.
The same jobs also passed in 50 freshly booted VMs. Kernel and archive
digests, job inputs and checked outputs matched across the two runs.

| Four-template batch | Parent and server setup (s) | Queue and VM deletion (s) | Final cleanup (s) | Total (s) | Jobs/s |
|---|---:|---:|---:|---:|---:|
| Restored | 25.618822 | 7.404847 | 0.298404 | 33.322073 | 1.501 |
| Fresh boots | 7.013340 | 110.763471 | 0.014828 | 117.791639 | 0.424 |

Setup includes pinning local inputs in the registry and starting a private
server. Only the restored run boots parents, takes snapshots and removes
parents during setup. Fresh boots happen in the queue. The totals exclude
the common runtime build, catalogue image creation and the local preparation
step. Including the runner's preparation, the totals were 36.509966 and
120.720930 s. This comparison used one worker. The laptop was never asked
to run 50 VMs simultaneously.

## How long did the first fork take?

For the four-template run, the first Go worker recorded an internal restore
of 423.054 ms. From the fork request, its API response arrived at 471.891 ms,
HTTP readiness at 570.550 ms and its first correct quote at 586.540 ms.
Those clocks overlap. Across the other 49 jobs the respective medians for
the API, readiness and first work were 48.415, 75.580 and 97.822 ms.
The later group includes different applications. Job order, caching and
host pressure can change these numbers.

[Per-job data](jobs.csv) uses microseconds. Each row describes a successful
attempt. For KVM, sort by the lowest `start_us` to find the first request.
For example, job-002 began before job-001 at four workers. Later medians
exclude that first request. Rows in the file are sorted by job ID.
The clock starts at the fork request, cold launch or native launch.
Rust checks a fresh fork acknowledgment. The HTTP probes check responses
before a separate operation. Deletion has its own timer.
[Template data](templates.csv) records parent readiness, snapshot API calls
and hashes. [Worker restore spans](restores.csv) are in server log order.
In parallel batches log order cannot identify a particular job.

## What changes with the worker limit?

The following **separate** batches used 25 Go quotes and 25 Rust sums each.
One run per cell. Each KVM job used its own 192 MiB guest. Counts come from
the running VM inventory sampled during dispatch. They establish observed
residency. They cannot measure how much guest CPU work overlapped.

| Workers | Fresh KVM (s) | Restored KVM (s) | Restored jobs/s | Fresh native (s) | Peak running VMs, cold / restored |
|---:|---:|---:|---:|---:|---:|
| 1 | 96.899428 | 13.518201 | 3.699 | 0.140314 | 1 / 1 |
| 2 | 49.501021 | 11.825515 | 4.228 | 0.089374 | 2 / 2 |
| 4 | 27.783296 | 11.267059 | 4.438 | 0.076866 | 4 / 4 |

The optional native control launched one fresh process per job with the
same input values and checks. Go used loopback HTTP. Rust used stdio
instead of guest file transfer. Native execution was fastest here and
shares the host kernel. Use the lightest isolation suitable for the job.
There was no four-template process control or live container comparison
in this series.

The four-worker restored run recorded one HTTP 429 quota refusal for
job-039. The runner waited for the one-second Retry-After interval and
retried the same ID. **51 attempts, 50 successful forks, 50 verified jobs.**
The other successful runs had zero retries. All success rows in
[the batch data](batches.csv) include setup, per-job teardown and final
cleanup. Throughput divides verified jobs by that wall time. The worker
limit does not imply a proportional improvement. For example, the first
fork API call at two workers took 1,101.474 ms. At four workers the median
first result across the 49 later successful attempts was 199.263 ms,
compared with 97.754 ms at one. Total batch time and individual latency
can move in different directions.

## A synthetic invoice pipeline

[Invoice demo at fe6b1a7](https://github.com/ip888/rust-nano-vm/blob/fe6b1a7d38904e1fd4a95d948354be752022991b/docs/invoice-stages.md).
An offline Rust parser stood in for the analyst model. It ran in a fresh
VM for each analysis attempt. The host checked integer cents against
Decimal arithmetic and kept durable stage and sink records in SQLite.
A deliberate omission triggered one correction in a new child. Each run
verified six invoices, four flagged documents, a 1,012-cent aggregate,
seven distinct forks and six unique local sink entries.

| Resident children observed | Total (s) | Revisions | Verified invoices |
|---:|---:|---:|---:|
| 1 | 6.567609 | 1 | 6 |
| 2 | 6.459031 | 1 | 6 |
| 4 | 5.945651 | 1 | 6 |

[Invoice trials](invoices.csv) time packing through server shutdown and
ledger close. They exclude shell compilation and preflight. Each wave
creates children serially and sends all requests before collection.
[Stage timings](stages.csv) include time spent waiting for peers.
The demo made no model, database network or SMTP calls. These results
cannot establish live AI throughput, production recovery or delivery safety.

## Reproduce and interpret

Use the [mixed runner at d36e919](https://github.com/ip888/rust-nano-vm/blob/d36e9192ae53418a59533cdcea0b3a76f9201ccc/docs/mixed-workloads.md)
and the invoice revision above in separate clean worktrees.
Follow the [binary QuickStart](../static-quickstart.md#build-once) once.
The trials reused verified local debug binaries on unchanged engine,
kernel and agent sources. Python used the JVM kernel profile. Node.js,
Go, Rust and the invoice worker used the OCI kernel profile. The Python
and Node.js catalogue guests used 384 and 640 MiB. Every guest had one vCPU.

The host was an i5-5250U with two cores, four threads, 7,835 MiB RAM,
Linux 7.2.11-arch1-1, KVM API 12, Rust 1.100.1, Go 1.27.5 and Python 3.15.2.
Use fresh paths and run one trial at a time. After preparing the two
catalogues, the four-template commands from the mixed checkout are

```bash
for mode in warm cold; do
  python3 -B -u tools/demo/mixed.py "$mode" "$work/four-$mode" \
    --runtime "$work/runtime" --workers 1 \
    --manifest tools/demo/mixed-catalogues.json --catalogues "$work/catalogues"
done
```

For the two-template series, run the default manifest with limits 1, 2
and 4 only while resources permit. Series names b1/b2/b4, cold1/cold2/cold4
and n1/n2/n4 correspond to warm, cold and native respectively. The
four-template pair is four/fc. The invoice trials are inv1/inv2/inv4.

The guard sampled available memory, disk, Linux memory PSI and process-tree
RSS/PSS approximately every 200 ms, including compilation. These are
sampled extrema across the command, including descendants visible at the
sample. They can miss short peaks and do not measure incremental memory
per guest. In the four-template warm run, peak sampled RSS and PSS were
348,308 and 328,293 KiB. Available RAM fell to 1,971 MiB and full memory
PSI avg10 reached 1.41%. The host OOM count stayed at six. The device was world-writable
and no cgroup memory ceiling was visible. No host permissions were changed.

An earlier [candidate](https://github.com/ip888/rust-nano-vm/commit/78784e26cebcb71bb402380d844cf9f3f8104f70)
stopped on memory pressure before any fork, then passed at one and two
workers. Its four-worker attempt stopped after 35 forks on a quota
refusal. The revised client honors the server limit. Separate interruption
checks during active dispatch left empty snapshot and IPC directories,
no remaining KVM users and no duplicate invoice sink records.
The warm runs preceded the corresponding cold controls. Template setup,
file transfer, the local API and the host's existing caches all affect
elapsed time. No attempt was made to equalize page-cache state.
These are small, ordered samples on one laptop. They do not predict costs
or performance on another host.
