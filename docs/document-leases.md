# Fenced document execution

[Document Pipeline](https://github.com/ip888/multi-agent-document-pipeline/pull/7)
owns durable intake and scheduling. The [execution backend](execution.md)
runs one bounded synthetic stage or a complete synthetic pipeline in a
fresh fork. No financial actions, model requests, live data or customer
database access are part of this example.

## Contract for the calling service

1. Bind a stable idempotency UUID to a durable input reference, SHA-256,
   run ID, job ID, stage, operation, configuration and retry policy.
   Return **accepted** only after committing intake. Resolve all duplicate
   submissions to the same receipt. Reject changed bindings.
2. Prepare a clean template once. Bind one `lease_client.Client` to an
   exclusively owned backend and its synchronous InvoiceDriver. Probe
   `backend.status()["capacity"]` before claiming. Keep the dispatch
   window bounded by the advertised slots and the caller's own quotas.
   The actual reservation is atomic inside submit. Hold no database
   transaction while waiting on a VM. Renew leases independently and
   stop the worker if renewal fails.
3. Pass a V1 `Lease(Request(...), idempotency_key, fence)` after each
   successful claim. Use `client.submit(lease, data, cancel_event, deadline)`
   with a finite absolute monotonic deadline. Queue callbacks must return
   Python booleans. Only literal `True` confirms ownership, start, commit or
   cancellation. Decode database values in the adapter. Strings such as
   `"false"` and nonempty error objects must never authorize work.
   The runner cache namespaces
   attempts by run, intake key and fence. The callback checks ownership
   after guest acknowledgment and durably records **started** with its
   worker identity before sending input. Guest allocation can precede
   this stage transition. The guest has no queue handle or credentials.
4. A pre-dispatch BUSY or validated fork quota 429 permits up to five
   attempts within the deadline, respecting Retry-After. Defer to the
   scheduler if exhausted. Inspect `backend.status(lease.attempt.key)`
   and `backend.result(lease.attempt.key)` for local state. A local result
   alone never means **completed**. Commit its digest and authoritative
   receipt atomically while checking all bindings, the current generation
   and unexpired database time under the row lock. Drop stale completions.
   On an uncertain outcome reconcile the ledger before any further work.
5. Use `client.cancel(lease)` for a durable cancellation and best-effort
   interruption. A cancellation event alone signals local intent. Join
   active work before cleanup. Use a new backend after a failed session.
   Reopen resources after each fork and authenticate from outside the
   snapshot. Real connectors need their own idempotency and fencing.
   This protocol cannot guarantee exactly-once external effects.

## Isolated verification

Use an existing, trusted local Docker daemon on the standard Unix socket,
a previously verified local postgres:17 image, an authorized regular
account and synthetic fixtures only. Use the
[pinned V2 migration](https://github.com/ip888/multi-agent-document-pipeline/blob/1710bab2449901f43b42e7dca80efb54acc1c1a2/src/main/resources/db/migration/V2__durable_job_storage.sql)
with SHA-256 `92a76d29df06ccfceea1db6602c490c124ef2ba419dcd904be45d33ba8232adb`.
The harness cannot target a database URL. It runs with no container
network, host mounts, published port, new credentials or image pull.
The disposable server uses local peer authentication and private tmpfs.
Docker access is privileged. Run only on an approved development host.

```sh
umask 077
python3 -B -m unittest discover -s tools/demo -p 'test_lease*.py'
python3 -B tools/demo/lease_proof.py "$TRUSTED_IMAGE_ID" "$V2_SQL" "$OUT/sql"
python3 -B tools/demo/lease_proof.py "$TRUSTED_IMAGE_ID" "$V2_SQL" "$OUT/jobs" \
  --runtime "$RUNTIME" --workers 2
```

Use new absolute output paths, an existing parent directory and the
standard external pressure supervisor. The second command needs only
local PostgreSQL via Docker. The last command also needs Linux x86-64
KVM, the Rust musl target and the source-built seven-file `bin` runtime
with trusted checksums. Check `proof.json` and the process exit code.
The container self-expires after 900 seconds. Failed cleanup is a failure.

V2 exposes leased, queued and dead states. Its API lacks a successful or
cancelled terminal transaction. The test-only `lease_proof.sql` keeps a
separate intake record and removes the queue row atomically on terminal
transition. Do not install this test schema into an application database.
The pipeline team needs to supply production terminal transitions,
heartbeat, artifact persistence, tenant quotas and reconciliation.
The controlled restart retains tmpfs. It does not test power loss, disk
durability, container replacement or the live application scheduler.

## Intel observations on 31 December 2026

Test code `555468a92dbbdafe00b278cfb0ce59410225ec27`, PostgreSQL 17.11,
local image ID `sha256:31ba9c94a03ada9988f2bb493a22a75eef3a185884533e5cdbcd498ea835b08f`.
Intel i5-5250U, Linux 7.2.11-arch1-1, 7835 MiB RAM, Btrfs. The production
worker from [#561](https://github.com/ip888/rust-nano-vm/pull/561) ran
with the other components built for `e03da3ce`. Guest memory was 192 MiB
per worker with a 512 MiB runner budget. Separate recovery controls
restarted the database, reclaimed fence 1 as 2, rejected a late completion,
cancelled the replacement and confirmed duplicate intake stayed terminal.

All 50 jobs (25 stage, 25 pipeline) completed on KVM with 50 distinct
worker IDs, peak two simultaneous running VMs, zero retries or deferrals,
no remaining guest or snapshot. The output digest ledger matched after a
second database restart. Batch elapsed 30.233214 s includes intake,
dispatch, restart and audit. The KVM harness including preparation and
teardown took 33.451607 s, excluding database provisioning and the
separate recovery control. Nearest-rank p50/p95 over 50 jobs were
296.599/383.073 ms from fork request through verified result, and
855.790/1105.417 ms from claim request through commit and final caller
verification. Driver time
includes the synchronous PostgreSQL callback via Docker.

| Storage entries | Completed | Single SQL batch elapsed s | VMs |
|---:|---:|---:|---:|
| 100 | 100 | 0.222643 | 0 |
| 200 | 200 | 0.310406 | 0 |
| 1000 | 1000 | 1.336857 | 0 |
| 5000 | 5000 | 16.868128 | 0 |

Each size uses generated hashes in a single SQL loop transaction with
exact ledger checks and no retries or deferrals. The timer includes
the Docker client, fixture setup and checks. No document processing or
concurrent scheduler is measured in these four rows.

## Guest file probes

Update the guest agent, worker, fleet and controller before enabling the
new polling client. Send `GET /v1/vms/{id}/files?path=...&probe_v1=true`
with the normal credentials and a URL-encoded guest path. VM ownership
checks still run first. Success returns the existing content array.
Without the flag a typed KVM guest read failure retains the legacy HTTP 500
`backend` response with redacted detail.

| HTTP | error.code | Action |
| --- | --- | --- |
| 409 | guest_file_pending_v1 | The guest reported a missing file. Poll only an expected path until the current deadline. |
| 403 | guest_file_forbidden_v1 | Stop and check guest permissions. |
| 504 | guest_file_timeout_v1 | Stop on agent or RPC timeout. |
| 502 | guest_file_transport_v1 | Stop on transport failure. |
| 500 | guest_file_io_v1 | Stop on guest I/O failure. |
| 500 | guest_file_unknown_v1 | Stop on an unclassified error. |

Any other status or malformed response is terminal for this probe.
Pending says nothing about lease ownership or completion. The client
must still verify the current lease, fresh fork acknowledgment, result
binding and business result. Cancellation and the original deadline
bound the polling loop.

The worker adds optional `guest_file_v1` detail to the existing `backend`
error frame. Older readers ignore it. Older workers lack typed detail
and cannot signal pending to this client. Older agents may classify
permission failures as I/O. Both paths fail closed. Consumers constructing
the Rust IPC error enum directly should use `Response::error` for legacy
errors or include the optional field when updating.
