# NanoVM workload roadmap

## Verified developer preview

Start with the [verified download](../README.md#quick-start-from-the-linux-download)
on Linux x86-64 KVM. The [advanced source build](static-quickstart.md) also
accepts a trusted, self-contained static Linux amd64
`ET_EXEC` binary. The Go HTTP service and Rust musl worker each passed
three sequential restores without Docker. [Java, Python and Node.js](intel-kvm-acceptance-2026-12-29.md)
have separate, workload-specific examples.

On the [Intel test host](static-intel-2026-12-30.md), fresh processes
were ready fastest for these tiny tasks. Including snapshot setup, one
case took longer than a fresh VM boot. Three cases finished sooner than
three fresh boots. That comparison tested only those two batch sizes.

A [separate Intel run](mixed-intel-2026-12-30/README.md) verified 50 jobs on
four templates in sequence, plus two-template batches with up to four
running guests. A synthetic invoice analysis stage used a deterministic
model stub and a host ledger. Live model integration remains future work.

## Planned workload tests

Use synthetic inputs and the [restore contract](workload-boundaries.md#restore-contract).
Capture idle applications without credentials, active connections or
pending writes. Check identity, entropy, clock and readiness after restore.
External databases and queues retain their own state.

| Use case | Resource and safety limits | Acceptance test |
|---|---|---|
| Backend APIs and business rules | Read-only rates, private ledger and deadline per billing job | Retry a charge. Verify one entry for the correct amount and unchanged sibling ledgers. |
| CLI, batch and ETL workers | Bounded inputs, scratch space and runtime per partition | Match reference checksums. Cancel midway, clear partial files and retry without duplicate output. |
| Proxies, DNS and protocol simulation | Private peers, per-run ports and fresh connections | Replay a trace across a disconnect. Verify replies, prevent duplicate writes and release ports. |
| CI/CD and integration tests | Private runners, scoped tokens, VM quotas and disposable dependencies | Give each suite seeded data and distinct ports. Check database isolation and capacity recovery after failure or cancellation. |
| AI tools and agent workflows | Approved tools, capped retries, external job ledger and local mail sink | Validate a synthetic invoice with exact decimal arithmetic and bounded revisions. Commit one result per run and stage. Distinguish stub and live model runs. |
| Edge and IoT | After ARM64 validation, enforce device RAM and storage budgets | Restore on the same device, reopen peripherals and reject incompatible snapshots before starting work. |
| NanoVM Remote | Private Linux engine, authenticated transport, project quotas and retention limits | Submit an approved digest. Verify status, access revocation, quota refusal and cleanup on disconnect. |
| Web Console | Browser client, expiring sessions and scoped, redacted logs | Inspect and cancel an owned job. Reject cross-project access and prevent duplicate submissions on reconnect. |

## Measuring mixed workloads at scale

Track queued jobs by stable ID. Set deadlines and retry limits. Reuse one snapshot
per compatible [template](templates.md) within a project. Key it by artifact
digest, boot configuration, runtime, CPU features and architecture. Start
with one worker. Try two, then four only when [host checks](kvm-host.md#quick-check),
disk space and memory pressure permit. On pressure, stop admission, cancel
outstanding work and check for leaked VMs and snapshots.

Count jobs, successful KVM forks, templates, peak active VMs, retries,
failures and mock runs separately. Compare cold KVM and the fastest
process or container meeting the same isolation needs. Use identical cases.
For JVM suites, compare the [JUnit example](../tools/demo/junit.md) against
parallel Testcontainers startup. Check database state after failures.

Publish sanitized trials with the commit, commands, hardware, sample counts,
throughput and peak resources. Separate preparation, snapshot, first and
later forks, readiness, first correct result and cleanup. Time parallel
batches by wall clock. Use [`nanovm analyze`](analyze.md) for sequential pairs.

## Distribution and platform gates

- **Runtime bundle.** The [Intel trial](local-intel.md) covers a clean
  download through cleanup on one existing KVM host. Repeat on fresh hosts
  with different distributions, kernel versions and CPU models. Verify the
  published checksums and SBOM for each release. Add release archive
  signatures and repeat failure and interruption tests before wider use.
- **Dynamic ELF and OCI.** Resolve the loader and libraries inside a pinned
  root filesystem without executing submitted code on the host. Pin OCI
  manifests by platform and digest. Apply layer order, whiteouts and launch
  settings. Reject unsafe paths, links, devices and oversized layers. Require
  two distinct real KVM workloads and regression tests for all five examples.
- **ARM64 design comes next.** Specify Linux boot, device tree, interrupt
  controller, registers and timers. Build a snapshot per platform from a
  compatible artifact. Require real ARM64 KVM for same-host restore and
  mismatch tests.
- **Remote and Console design.** Prototype privately using the
  [OpenAPI contract](openapi.json) and mock backend. Require a
  [security review](threat-model.md) and controlled KVM tests before
  exposure. Native Windows, macOS and browser execution remain deferred.
