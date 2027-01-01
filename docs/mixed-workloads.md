# Run a bounded queue of mixed workloads

Each synthetic job gets one **fresh guest** in KVM mode. The default
[manifest](../tools/demo/mixed.json) specifies 50 logical jobs, alternating
25 Go HTTP volume quotes and 25 Rust files with three line items. Job numbers
supply the input. The controller verifies each amount, inherited state,
counter, fresh entropy and unique fork identity. Rust also acknowledges the
current fork ID. No real payments, documents or external writes are involved.

## Try the demo

Use a trusted checkout and the [local runtime build](static-quickstart.md#build-once).
Run as an unprivileged user on Linux x86-64 with KVM. Install both Go and
the Rust musl target. Keep the runtime, kernel, tools, fixture inputs and
private work directory trusted. Each output path must be new and short.

```bash
python3 -B tools/demo/mixed.py warm "$work/w1" --runtime "$work/runtime" --workers 1
python3 -B tools/demo/mixed.py cold "$work/c1" --runtime "$work/runtime" --workers 1
```

The optional process control **runs the two repository examples on the host**
in fresh processes with the same inputs and checks. Go uses loopback HTTP,
Rust uses stdio. Neither provides guest kernel isolation.

```bash
python3 -B tools/demo/mixed.py native "$work/n1" --workers 1
```

Change the manifest count to 1–50 in a private copy and pass `--manifest PATH`
for shorter trials. The schedule accepts only the two supplied template
sequences. The worker limit is 1, 2 or 4. Start with one and check host
pressure and cleanup after each run. Every static guest uses one vCPU and
192 MiB. The controller checks capacity at startup and admission. On a
shared host, enforce a separate memory and disk guard. Stop on pressure.
A worker limit does not guarantee simultaneous execution.

## Add the two catalogue services

For a separate, single-worker test, follow the
[catalogue instructions](../tools/demo/README.md) to build trusted Linux amd64
images. Put the Python and Node.js archives in a private directory named
`$work/catalogues` as `python.cpio.gz` and `node.cpio.gz`. Include the matching
Python kernel as `bzImage-jvm`. Node uses the runtime's OCI kernel. Verify
all inputs before use. The trial records hashes of local files, which do
not authenticate their provenance. Allow space for all four snapshots.

```bash
python3 -B tools/demo/mixed.py warm "$work/four" --runtime "$work/runtime" \
  --catalogues "$work/catalogues" --manifest tools/demo/mixed-catalogues.json
```

The mix contains 20 quotes, 20 file sums, five Python SQLite lookups and
five Node.js index lookups. Each catalogue has 300,000 rows. Check the
cheapest product, counter and fresh token. The catalogue guests use 384 MiB
and 640 MiB respectively. Use `cold` and a fresh directory for a cold control.
There is no four-template native mode.

## Read the result

One compatible snapshot per template, no cross-template restore. The private
control plane keeps a separate worker for each VM. A bounded host queue
admits jobs by stable ID. Each attempt receives a fresh guest or process.
The default 30-second job budget starts at admission and includes teardown
and up to one retry. Set `--timeout` in seconds and `--retries 0` to disable
replays. The private fleet pauses new fork requests on a recognized HTTP 429
fork quota refusal. It respects the server's Retry-After and charges the retry
to the same job budget. The refused request created no guest. If a peer
starts a quota pause while a job waits for capacity, the unsent job
releases its slot and waits within its existing admission deadline.
It rechecks host capacity without spending a retry. The admission time
adds the reservation waits and excludes the quota pause. A transient gateway failure during isolated work may retry the same
ID after successful deletion. Cleanup has its own transport timeout and can
outlast the job budget. Cancellation stops admission, joins worker threads
and tears down the private fleet. A failed batch exits nonzero. Keep logs
private and verify empty snapshot and IPC directories before removing output.

On success, inspect `summary.json`. Results are sorted by job ID. Timing
values and actual completion order vary. Counts distinguish attempts,
successful logical jobs, retries, quota refusals, actual forks and the maximum observed running VM
inventory during jobs. The samples do not establish CPU overlap.

- `prepare_us` includes preflight, compilation and packing. `total_us` measures
  elapsed batch time including private server startup, warm parents,
  snapshots, execution and teardown. Throughput uses this total. Compare
  `elapsed_with_prepare_us` when build costs matter.
- `setup_us` ends before queue dispatch. `run_us` includes job deletions.
  `cleanup_us` includes the remaining teardown. Use wall time for parallel runs.
- For each successful attempt, `fork_api_us`, `ready_us` and `first_result_us`
  share a start at the fork request. Cold and native cases start at fresh
  launch. `delete_us` is separate. Per-attempt times omit earlier failed attempts.
  The Rust ready file is inherited. A matching acknowledgment is required
  before accepting work. The host verifies all returned values before success.

See the [Intel rc2 replay](mixed-intel-rc2/README.md) for 1, 2 and 4 worker
measurements, raw timings and reproducible checks for both batch sizes.

## Optional local admission budget

Use `--budget-mib 512 --workers 4` with the warm or cold command above to
let four dispatch threads share a 512 MiB worker reservation budget. With
two 192 MiB templates and 64 MiB overhead per launch, at most two can run
at once. Omit the budget for the original fixed-width comparison. The limit
applies to one private runner. Keep the usual host guard and per-guest limits.

A reservation covers launch through deletion. Its size is the larger of
configured guest RAM and observed Linux worker peak RSS for that template,
plus 64 MiB. The runner samples VmHWM before teardown when procfs allows
it. Missing observations never reduce the configured reservation. Admission
also subtracts open reservations from current available RAM and disk,
conservatively counting some resources twice. It leaves at least 1350 MiB
of RAM and 1750 MiB of snapshot disk in the admission calculation.
Swap free below 4096 MiB or full memory PSI avg10 at or above 1% pauses
new launches. Recovery requires readings at or below 0.5% at least two
seconds apart and adequate swap. A changed OOM counter aborts the trial.

Inspect `capacity`, `peak_reserved_slots`, `deferrals` and per-result
`admission_us` in the summary. Slot counts are estimates at that instant.
The initial check fails fast. The original host and cgroup preflight still checks
the full requested width. Once that check passes, each warm template can
wait up to 45 seconds for admission before boot. Waiting holds no slot.
The same recovery interval applies between templates. After any quota
wait, a worker waits up to five
seconds or half the remaining deadline for capacity, whichever is shorter.
If still saturated it fails with a final JSON line containing `status=BUSY`,
`retryable=true`, the reason and `retry_after_ms` (exit 75). Wait at least
that long and recheck host resources before starting a new synthetic run.
Admission never acknowledges or persists documents on behalf of a caller.
