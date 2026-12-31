# Local execution contract v1

Use a trusted, private, verified source runtime on Linux x86-64 with KVM.
Run as a regular user with Go/Rust demo prerequisites and the Rust
x86_64-unknown-linux-musl target. Use absolute paths and a new output directory.
The runtime's bin directory needs nanovm, nanovm-control-plane, nanovm-agent,
nanovm-jailer, nanovm-vmm-child, kernel, busybox and a trusted SHA256SUMS
containing exactly those seven entries.

```sh
python3 -B tools/demo/documents.py "$runtime" "$out" \
  --operation both --jobs 2 --workers 1 --budget-mib 512
```

Start with one worker. Select `stage` for a deterministic invoice analysis,
`pipeline` to include a final decision in the same fork, or `both` to
alternate. Each runs one static worker with synthetic data and an independent
host oracle. No network, tenant data, credentials or job identifiers belong
in the template. Supply fresh input only after fork acknowledgment and clock
sync. Treat result files as private. The caller owns their retention.

## Adapter boundary

[execution.py](../tools/demo/execution.py) defines Request, Result, Driver
and Backend. [InvoiceDriver and batch](../tools/demo/documents.py) implement
a local reference. A new trusted Driver prepares a clean template, runs one
side-effect-free operation in an isolated guest and deletes it before returning.
Cleanup must remove the template and verify empty inventory. Use a fresh
runner for each trust boundary.

1. Create Backend with an Admission budget, template name and session limit
   (1–5000). Call prepare once. Inspect status for available_slots, estimated
   next_mib, observed_peak_mib, remaining session entries and host pressure.
2. Submit Request with run_id, job_id, stage_id, operation, input_sha256 and
   timeout_ms plus immutable input bytes. Submit blocks. Bound parallel calls
   by slots and a small dispatch window. Preserve the original deadline on
   deferral. BUSY before admission or verified fork quota refusal releases
   capacity. Honor retry_after_ms. The CLI exits 75 if still deferred.
3. Inspect status(key) or call cancel(key) from another thread. Cancellation
   is cooperative. Join calls and check cleanup even on timeout or interrupt.
   An ambiguous failure invalidates the session. Never replay a started job.
4. Retrieve result(key) only after verification. Identical completed submissions
   reuse the result. Conflicting or concurrent duplicates fail. Each accepted
   output is bounded to 64 KiB and tied to a unique worker. End with cleanup
   in a finally block. Keep sessions short to bound retained output memory.

Idempotency lasts for this process and session. The
[Document Pipeline roadmap](https://github.com/ip888/multi-agent-document-pipeline/pull/7)
owns persistent intake, leases, scheduling, tenant quotas, model calls,
external connection lifecycle and fenced result commits. Before integration,
test restart and replay against that durable store, validate each result
against the original artifact hash and lease, defer on capacity and never
acknowledge an unpersisted job. No external model was exercised here.

## Intel trial record, 31 December 2026

Same Intel host as the capture study. Kernel SHA-256
`db0f52bc87ba4bc49c2aef32be9ce71610022e8879ddf5abf09dee744f0a1750`,
source KVM worker `0cba8060f74d72516c9f9e0e99eb35588d71f497cadfd0aab32be7c4bbb7cfb9`.
Invoice archive `087dd70cb22789768729e574d67d08cbc87889756673fff939f9d2126e582589`.
Used the command above with a 1024 MiB budget and these job and worker counts.
[Individual timings](execution-trials.csv) in µs. Wait includes time from
batch creation to the admitted submission, including deferrals. Service
includes guest teardown. Batch rate excludes preparation and final cleanup.
Peak tree PSS is sampled after verified results, in KiB.

| Jobs | Width | Peak live | Median wait ms | Median service ms | Jobs/s | Peak PSS | Full seconds |
|---:|---:|---:|---:|---:|---:|---:|---:|
|4|1|1|211.82|135.11|7.41|45005|3.481|
|6|2|2|153.86|146.29|12.45|47086|3.506|
|8|4|2|164.74|149.96|12.70|48625|3.509|
|50|4|2|1593.55|147.63|11.52|49535|7.312|
|12|4|2|214.64|217.48|16.71|49544|3.549|
|4 synchronized|4|4|1.78|242.81|15.04|50787|3.033|

First three runs on 9a22015. Its initial 50-job attempt failed with HTTP
429. Remaining rows on f17a69d after correcting pre-dispatch backpressure.
50 verified results, nearest-rank p95 wait 3938.501 ms and service
224.113 ms, four admission deferrals, seven quota refusals, zero execution
retries. One admission deferral on the eight-job run. The synchronized
diagnostic held all four acknowledged workers at a test barrier immediately
before file input and checked four distinct running IDs in every inventory
response. This deliberately extends service time. The unsynchronized runs
never demonstrated four concurrent invoice VMs. All tabulated runs exited
zero with empty inventory, no new OOM and verified results. A separate
post-fork cancellation deleted the guest and a fresh session completed one job.

The mixed Go/Rust warm run with four workers and the same budget completed
50 jobs, at most three observed guests, 54 attempts including four retries,
two quota refusals, two admission deferrals, zero failures, 12.277 s full
elapsed. Counts 100, 200, 1000 and 5000 exercised a serial in-memory
contract test with duplicates and exhaustion only. No large-queue KVM
or production throughput claim.

## Durable caller handoff

Use the [host lease adapter and disposable PostgreSQL proof](document-leases.md)
to test caller-managed idempotency, expiry, terminal fencing and restart.
The runner still owns only local execution and cleanup.
