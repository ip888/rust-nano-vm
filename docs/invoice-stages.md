# Run a synthetic invoice analysis stage on KVM

This demo fans out **analysis stages** across fresh microVMs. A Python controller
ingests generated invoices, reviews results and collects them in a host SQLite
ledger. A static Rust worker plays the analyst using a deterministic parser in
place of a model. All inputs are synthetic. There is no SMTP, live LLM, external
database or network request from the worker.

## Try it

Follow the [binary QuickStart build](static-quickstart.md#build-once) on Linux
x86-64 with KVM. Use an unprivileged account, a private short path and the Rust
musl target. With the same shell and the verified local runtime, run one trial
at a time. Check available memory, disk and pressure between trials.

```bash
tools/demo/invoice-demo.sh "$work/runtime" "$work/invoices-1" --jobs 6 --workers 1
tools/demo/invoice-demo.sh "$work/runtime" "$work/invoices-2" --jobs 6 --workers 2
```

The script verifies local runtime checksums and builds the repository worker.
Each run requires a new output path. The controller accepts 1–50 invoices and a
wave limit of 1, 2 or 4 guests. Start at one and stop increasing the limit on
pressure, OOM, or a failed check. Each child has one vCPU and 192 MiB of guest
memory. The controller checks headroom before setup and each wave. These checks
do not reserve memory. Use a separate resource monitor on shared hosts.

Six invoices should produce seven distinct forks, one deliberate revision,
six local sink records and four invoices with discrepancies. Their combined
line-item sum should be 1,012 cents. The first extraction drops a line,
so the controller repeats that analysis in a **new child**. The other
discrepancies are legitimate invoice findings. Review must keep them.

Inspect `trial/summary.json` under the new directory after a clean exit. It
includes the kernel and guest image hashes, counts, peak resident children,
sanitized samples and monotonic timings in microseconds.

- `parent_ready_us` covers parent creation through the idle and UID checks.
  `snapshot_us` covers the snapshot request only.
- `fork_us`, `ready_us` and `result_us` all start at each fork request. Ready
  includes the clock check and a matching acknowledgment. Result includes
  waiting for the rest of the wave and receipt of the bound response.
  `delete_us` covers that child's delete request.
- `peak_resident_children` counts children observed in the VM inventory before
  dispatch. Requests go to all children before the controller collects results.
  Fork requests are serial. This measures residency, without establishing how
  much guest CPU work overlapped. `runner_tree_kib` samples the controller and
  its descendants once per wave after dispatch. Each wave member shares that
  RSS/PSS sample.
- `elapsed_us` covers packing through server shutdown and ledger close. It
  excludes the shell's compilation and preflight checks. Do not infer model
  throughput or production cost from the fixture.

## Execution and recovery contract

1. Build a digest-pinned initramfs with the unprivileged worker and external
   network interface down. Boot one parent, preflight the fixed-point parser,
   verify no job, result, child identity or acknowledgment is present and
   snapshot the idle parent. No customer input, credentials, model sessions,
   transactions or application randomness enter the snapshot.
2. Create a batch identifier and one `run_id` per invoice on the host. Persist
   the source and each dispatch checkpoint outside the guest. After each
   restore verify its fresh identity, clock and worker acknowledgment. Inject
   the synthetic request, `stage_id` and a one-use response ticket through
   guest-local files. The ticket only correlates this result with its request.
   It grants no external rights and is omitted from the ledger and summary.
3. The guest reports line count, exact sum, total mismatch, amount-due mismatch
   and duplicate item/amount pairs. The format accepts three nonnegative
   amounts with at most eight whole digits and exactly two decimals. The
   guest computes integer cents. The host independently checks complete
   extractions using Python Decimal. An incomplete extraction gets at most
   two revisions. Identity errors, wrong arithmetic and transport failures
   abort the trial.
4. Checkpoint each review and commit one local sink row per run. Repeating a
   key with identical contents is safe. Conflicting contents fail. Compare
   every sink record against its invoice. No mail is drafted or sent.
5. The private runner deletes owned snapshots and VMs on errors and normal
   shutdown. Interrupts use the same teardown. An interrupted ledger can show
   partial work. There is no automatic replay. Check for a clean exit and
   empty `trial/ipc` and `trial/snapshots` before removing only the trial
   directory. Retain private diagnostics after failures.

## Mapping to an agent pipeline

The read-only [reference at f089b29](https://github.com/ip888/multi-agent-document-pipeline/blob/f089b29c3c960cd058be1e77d5fe923d33c5d222/README.md)
uses Spring AI, Ollama, PostgreSQL and SMTP. Its
[orchestrator](https://github.com/ip888/multi-agent-document-pipeline/blob/f089b29c3c960cd058be1e77d5fe923d33c5d222/src/main/java/io/github/ip888/docpipeline/pipeline/PipelineOrchestrator.java)
queues work on one execution thread and marks interrupted runs failed on restart.
The demo adapts the Ingestor → Analyst → ArithmeticCheck → Editor pattern and
the bounded revision policy. It does not run or alter that service. Its
[BigDecimal checks](https://github.com/ip888/multi-agent-document-pipeline/blob/f089b29c3c960cd058be1e77d5fe923d33c5d222/src/main/java/io/github/ip888/docpipeline/agent/ArithmeticCheck.java)
cover broader inputs than this fixed-format fixture.

For a live experiment, keep orchestration, durable history and the model on
separate approved hosts. [LangGraph checkpoints](https://docs.langchain.com/oss/python/langgraph/persistence)
or [Temporal workflows](https://docs.temporal.io/ai) can manage progress across
worker failures. A VM snapshot covers only the idle execution environment.
Before enabling any external call, validate a private authenticated channel,
issue short-lived permissions scoped to the run and stage after restore, and
reconnect only the required services. Make cancellation revoke those grants.
Keep notification effects behind a durable outbox and receiver-side idempotency.
First compare a serial baseline with limited fan-out against an isolated Ollama
endpoint and a disposable sink. Record queue delay, model saturation, retries,
accuracy and total time. Leave the model and open connections out of the snapshot.

## Offline checks

```bash
python3 -B -m unittest discover -s tools/demo -p test_invoice.py
rustc --edition=2021 --test tools/demo/apps/invoice/worker.rs -o "$work/invoice-test"
"$work/invoice-test"
```
