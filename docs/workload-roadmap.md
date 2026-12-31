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

## Real cross-platform demonstrations (owner priority, 2026-12-30)

**Product rule:** a public Quick Start must exercise real, observable NanoVM
functionality, even if only a small, controlled workload is supported. The
portable mock lifecycle remains useful for development, protocol tests and
offline education, but is not evidence of guest execution, VM isolation,
snapshot restore or acceleration. Clearly label it as simulation and move it
out of the primary Quick Start once a verified real alternative is available.
Keep the existing verified Linux x86-64 KVM Quick Start available throughout.

### P0 — Remote Quick Start (bring your own or organization-provided KVM host)

Continue [PR #520](https://github.com/ip888/rust-nano-vm/pull/520) rather than
duplicating the existing remote client. Its initial transport is explicit
OpenSSH to an already configured, authorized Linux x86-64 KVM host, not a
hosted service or a public REST endpoint. Support macOS and Windows clients
and document Linux clients where applicable. A remote host can be a spare
Linux PC on the same private network, a company server or a compatible cloud
instance chosen and administered by the user. The host operator installs
the verified NanoVM runtime and enables authorized access; the client does
not silently provision infrastructure. Docker, WSL or a generic VM alone
does not prove KVM is available.

Acceptance: on two distinct authorized computers, from a clean client
installation, verify host identity and actual KVM access; prepare a trusted
sample, create a real warm snapshot, restore at least two real guests with
distinct identities and independent results, record readiness and correct
output, and clean up guests and snapshots. Test timeouts, cancel/disconnect,
wrong platform, denied access and host-key mismatch. Keep the control plane
private; do not expose an unauthenticated API. Document exact versions and
commands and publish sanitized evidence distinguishing client tests from
actual remote KVM execution. No claim of remote acceptance until proven.

### P0 — Linux ARM64 KVM (active core runtime priority)

[Track ARM64 in #527](https://github.com/ip888/rust-nano-vm/issues/527).
The [capability probe](https://github.com/ip888/rust-nano-vm/pull/524)
is merged. Linux ARM64 KVM is in active development and is not yet
supported. Follow the [ARM64 acceptance plan](arm64-kvm.md).
A0 passed native non-KVM CI and userspace emulation. A1 requires a qualified host. Each
later stage depends on the previous one. Continue the x86-64 work below
in parallel and prioritize urgent release or security fixes.

- **A0 (merged):** separate architecture-specific KVM boot and machine-state
  paths behind the existing Rust Hypervisor contract; pin AArch64 fixtures,
  build native ARM64 artifacts, add pure boot-layout/device-tree and
  manifest compatibility tests on CI, keep x86 regression tests green.
- **A1:** establish an authorized ARM64 KVM test host and run the existing
  opt-in probe. A Mac with Apple Silicon may build/test Linux ARM64 code in
  a Linux VM; actual nested KVM requires a host that reports nested
  virtualization support, an appropriate macOS/VM backend, and working
  read/write /dev/kvm in the Linux guest. Apple documents M3 and later
  support; M1/M2 must not be assumed to provide nested KVM. Check host
  capability, Linux ARM64 kernel and positive vCPU initialization. Record
  nested vs native environment. If unavailable, continue build/unit tests
  while arranging approved native ARM64 KVM hardware. No paid cloud
  provisioning, host security changes, or privileged access without owner
  approval. An ordinary ARM64 CI runner alone is not hardware acceptance.
- **A2:** boot one real AArch64 Linux guest with the documented boot protocol,
  GICv3, PSCI, timer and agent handshake. Use one small trusted workload
  and verify its output.
- **A3:** implement architecture-tagged snapshot/restore including CPU
  registers, interrupt controller, timers, memory and device state;
  reject cross-architecture and incompatible manifests. Restore three real
  clones with distinct identities, independent writes and verified results;
  test failures, teardown, memory bounds and clock/entropy behavior.
- **A4:** real-hardware acceptance, including a native ARM64 KVM host for
  release evidence; repeat real x86 acceptance. Publish measured results
  with exact commit, CPU, kernel, nested/native status and reproducible
  commands. Only then expose real ARM64 KVM as supported in Quick Start.
  Nested results do not establish native server performance; mock and
  compilation checks are never represented as boot/restore success.

### Intel checkpoint, 31 December 2026

- **X0**. The [paired capture study](capture-2026-12-31/README.md)
  measures lower host write volume for small Go and Rust guests.
  Retain the original Java pressure stop. These trials do not establish
  Java acceptance or lower memory requirements for arbitrary applications.
- **X1**. The [source candidate](local.md#verify-an-application-in-a-source-candidate)
  validates application hashes and explicit profiles. The published rc2
  download retains its original static workflow.
- **X2**. The [local execution adapter and evidence](execution.md) cover
  synthetic stages, a full deterministic job, capacity, cancellation and
  idempotency. The 50-job run peaked at two live invoice workers. A separate
  synchronized check observed four. Large sessions used an in-memory driver.
- **X3–X5**. Keep the remote client behind two-host validation.
  The [private trial](../tools/private-console/README.md) uses the pinned
  Rust example. Check the [release gates](release-readiness.md) before
  changing the download or publishing support claims.
- **ARM64**. Both architecture probes passed on the capture change.
  [Native qualification](https://github.com/ip888/rust-nano-vm/issues/527)
  still precedes any ARM64 KVM support claim.

### Independent x86-64 product checklist

At main `4a854ea`, the [Petclinic pressure check](petclinic-pressure.md)
blocked during capture. The source-only dynamic ELF and local OCI work
(#533 and #536) still needs broader X1 qualification. The
[366-result check](mixed-intel-rc2/README.md) and
[private console](../tools/private-console/README.md) exercise pinned
examples. The released Linux x86-64 v0.0.4-rc2 bundle is the engine used
for these trials. Use the checkout for the newer tools. Portable packages
simulate the lifecycle. Two-host acceptance of #520 is still open.

Use the [real Linux Quick Start](../README.md#quick-start-from-the-linux-download)
as the regression baseline for each change. X1, X2 and X3 can proceed
independently against X0. Recheck X0 before promoting each new capability.
X5 applies throughout. No item depends on ARM64 availability.

| Stage | Evidence needed to close the stage |
|---|---|
| X0 · P0 release reliability | Reproduce checksum, SBOM, doctor, setup, snapshot, private state, cancellation, failures and teardown on fresh Intel and AMD hosts across distributions and kernels. Keep CI, Clippy, security checks and every download link green. Record memory pressure and first-fork outliers. Check early Java fork IDs separately from warm recovery. |
| X1 · P0 Binary First | Preserve the [static contract](static-quickstart.md) and give actionable diagnostics. Verify pinned guest-only dynamic linking and digest-selected local OCI layers, whiteouts and launch settings. Apply the rejection tests below, demonstrate two trusted KVM workloads and rerun Go, Rust, Python, Node.js and Java. |
| X2 · P0/P1 workload coverage | Exercise API, ETL, proxy, CI and synthetic agent jobs with bounded resources. Check replay, idempotency, private DB and network state, first result and cleanup. Repeat at one, two and four active guests within capacity. Compare fresh boots and equivalent native or container work. Report trial counts, p50/p95, throughput and peak usage including setup and teardown. Higher concurrency requires an authorized larger host. Live model integration depends on separate pipeline acceptance. |
| X3 · P0 remote access | Finish [the existing client PR](https://github.com/ip888/rust-nano-vm/pull/520) using the two-host checks above. Keep SSH host and key checks strict and the engine private. |
| X4 · P1 private console | Build on X0 and bounded X2 presets. Verify authenticated access, allowlisted artifact digests, quotas, admission limits, isolated sessions, cancellation and a kill switch before considering any hosted service. Public access and provisioning require separate approval. |
| X5 · P1 release quality | Verify clean installs and platform-specific instructions. Document restore and security limits, reproducible measurements, triage and feedback. Track archive signing, Windows publisher identity and macOS notarization separately. Keep native Windows and macOS engines at P2. |

### P1 — Project-operated public interactive demo (no user server required)

Plan a browser-based trial on a separately operated, isolated Linux x86-64
KVM runner. The visitor selects an approved preset workload, requests a
bounded real snapshot/restore trial, sees real fork identities, correct
sample results, cleanup and run-specific timings (including preparation).
No requirement to install software, provide Linux hardware or enter SSH
credentials. This is a distinct deployment from the public static website;
no demo host, endpoint, budget, availability or cloud purchase is implied
by this roadmap. Evaluate viable KVM-capable hosting, capacity, running
costs and operational responsibility, and get owner approval before
provisioning paid infrastructure or exposing a service.

Start with synthetic inputs and a fixed allowlist of signed/pinned sample
artifacts; no arbitrary executable uploads, secrets, personal data, shell
access or outbound Internet in guests. Require authenticated internal
transport, scoped per-session access, rate limits, strict VM/time/storage
caps, bounded admission and queueing, no cross-session reads, cancellation,
automatic cleanup and a kill switch. Require threat-model review, isolation
and abuse tests, controlled real KVM acceptance and measured capacity before
public exposure. Display actual measured results and limits, never mock
output as proof; when no runner is configured or available, show that state
and link to the verified Linux guide and measured evidence.

### P2 — Native macOS and Windows hypervisor support

Research and stage independent backend implementations for Apple Silicon
(macOS Virtualization.framework / Hypervisor.framework as applicable),
Windows (Windows Hypervisor Platform / Hyper-V as applicable). Linux
ARM64 KVM is the independent P0 track above. Confirm hardware, OS and API capabilities ahead of implementation;
do not infer support from building an ARM binary or from nested virtualization
alone. Define architecture-specific boot, CPU/device state, timers, memory
and I/O restore contracts. Reuse the hypervisor interface without promising
portable snapshots across architectures or hypervisors. Gate each platform
on real hardware: boot a trusted guest, snapshot, restore independently at
least twice, prove correct workload results and isolation/cleanup, reject
incompatible snapshots, test failures and publish reproducible timings.
Mocks remain CI aids, not acceptance. Enable each public download only when
its verified capability is documented.

These priorities do not replace existing workload compatibility and safety
gates. Keep Document Pipeline development separate.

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
- **ARM64 design and implementation (P0).** Specify Linux boot, device tree, interrupt
  controller, registers and timers. Build a snapshot per platform from a
  compatible artifact. Require real ARM64 KVM for same-host restore and
  mismatch tests.
- **Remote and Console design (P0/P1).** Keep the engine private and use the
  [OpenAPI contract](openapi.json) where applicable. Require a
  [security review](threat-model.md) and controlled real KVM tests before
  exposure. Native Windows and macOS support are P2; no capability is
  claimed until hardware acceptance passes.
