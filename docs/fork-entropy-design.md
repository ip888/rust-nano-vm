# Fork-time entropy and secret rotation (G4)

**Status: prepared, not closed.** This PR lands the proto RPCs, the
guest-agent handlers, and the host-side plumbing. On production
today the hook is a no-op because the snapshot path refuses VMs
with a vsock device (`crates/vm-kvm/src/lib.rs:1987-1992`). G4 only
closes once **either** snapshot-with-vsock lands **or** a VMGenID
device lands — see "What closing G4 for real takes" below. Until
one of those ships, tenants still have to follow threat-model.md
§6.4 (snapshot before outbound TLS; fetch per-tenant secrets
post-fork; don't generate long-lived keys in the first few ms
after fork).

## Problem

A snapshot captures guest RAM and vCPU state verbatim. Every fork
restored from that snapshot starts with byte-identical:

- Linux kernel RNG pool (`/dev/{u,}random` next bytes are predictable
  across forks for the first few milliseconds until interrupts add
  entropy),
- userspace PRNGs already seeded at snapshot time (Java
  `java.util.Random`, `SecureRandom` instances with a cached seed,
  OpenJDK's hash seeding pool used by `HashMap`),
- any in-RAM session keys (outbound TLS, JWT signing keys loaded into
  a key manager bean) and config-materialised application secrets.

Nothing in the control plane distinguishes fork #1 from fork #N from
the guest's point of view. See threat-model.md §6 and G4.

## Comparable mechanisms

- **VMGenID device** (ACPI 0x82 identifier, Microsoft spec; Linux
  5.18+ driver `drivers/virt/vmgenid.c`). The hypervisor writes a
  fresh 16-byte identifier into a well-known guest-physical page on
  restore and raises an ACPI notify. The Linux driver reseeds the
  kernel CRNG from the new value and signals userspace via a netlink
  broadcast. Firecracker and cloud-hypervisor both offer it. This is
  the "right" long-term fix for part (a) — the kernel does the work
  with no guest-agent round-trip — but it requires ACPI table
  plumbing we do not have yet. Scheduled as a follow-up; not in this
  PR.
- **Firecracker entropy device** (`virtio-rng`) continuously feeds
  the guest kernel pool. Also useful but does not fix the "first few
  milliseconds after fork" window — virtio-rng is pull, not push —
  and does not address userspace PRNG freeze.
- **AWS Nitro Enclaves**: every enclave boot gets a fresh attestation
  doc; applications are expected to re-seed on boot. We cannot force
  a reboot per fork (that defeats the point of fork), so the
  equivalent is a post-fork hook the application opts into.
- **Google gVisor fork semantics**: sentinel re-reads
  `/dev/urandom` into its own CSPRNG on each sandbox start. Same
  idea: push fresh bytes after restore.

## Decision for this PR

Two complementary mechanisms, one proto-level RPC each. Both run over
the existing vsock transport used by `guest-agent`. Neither requires
new unsafe code in the guest.

### 1. Kernel RNG reseed (`ReseedEntropy { seed }`)

Host reads 32 bytes from host `/dev/urandom`, sends them as the `seed`
field of a new `ReseedEntropy` request. The guest-agent:

1. Writes those bytes to `/dev/urandom`. Per `random(4)` this mixes
   into the kernel's **input pool**.
2. Issues `RNDRESEEDCRNG` ioctl (Linux 5.14+; `_IO('R', 7)`) to
   force the ChaCha20 CRNG to reseed from the input pool
   immediately.

**Both steps are required.** Writing alone is not enough: Linux's
output stream (`/dev/urandom`, `getrandom(2)`) runs on a per-CPU
ChaCha CRNG that reseeds from the input pool only on a schedule
(every ~5 min, or on explicit `RNDRESEEDCRNG`). Without the
ioctl, two forks that share pre-fork CRNG state can keep producing
the same bytes until the next scheduled reseed. With it, the first
userspace `getrandom(2)` after the RPC lands sees reseeded output.

On older kernels (< 5.14) the ioctl returns `ENOTTY`; the agent
treats that as a soft failure (the input-pool write still
happened, and `add_interrupt_randomness` from boot interrupts
pushes the CRNG toward divergence within milliseconds). V1 target
is Linux 5.10+ (Ubuntu 22.04 LTS). Modern distros ship 5.15+ where
the ioctl is universally available.

The agent does one, tightly-scoped `unsafe` call for this ioctl
(`libc::ioctl`, no user-memory argument). It is the single
`#[allow(unsafe_code)]` site in the binary; every other function
stays safe (`#![deny(unsafe_code)]` at crate root).

### 1a. Userspace PRNGs the kernel reseed does **not** fix

`java.security.SecureRandom` defaults depend on the JDK and
configuration:

- **"NativePRNG"** (OpenJDK default on Linux) reads from
  `/dev/urandom` on every `nextBytes`. Transparent beneficiary of
  the kernel reseed — once the CRNG reseeds, its output changes.
- **"NativePRNGBlocking" / "NativePRNGNonBlocking"**: same — read
  from `/dev/random` / `/dev/urandom` on demand.
- **"SHA1PRNG"**: seeds **once** at instantiation from
  `/dev/urandom`, then runs a SHA-1-based deterministic state
  machine. Two forks that instantiated `SecureRandom.getInstance("SHA1PRNG")`
  before snapshot share state. Kernel reseed does **not** help.
- **"DRBG"** (JDK 9+ `SP800-90Ar1`): seeds at instantiation, reseeds
  from `/dev/urandom` only after `reseed_interval` requests (default
  2^48 — effectively never for a long-lived process). Also
  unaffected by the kernel reseed in practice.
- **`java.util.Random` / `ThreadLocalRandom`**: not cryptographic;
  pure userspace state, never reads the kernel pool.

The **`NotifyFork` RPC** (§2) is what addresses this: applications
observe the new `fork_id` and call `SecureRandom.getInstanceStrong()`
or `instance.setSeed(someFreshSeed)` to re-seed their cached DRBGs
and PRNGs. A JVM shim (follow-up PR) will plumb this into Spring
Boot / Micronaut / Quarkus as a `@ForkListener` bean, with concrete
guidance per instance type:

| Provider        | On fork_id change |
|-----------------|-------------------|
| NativePRNG*     | No action needed (reads /dev/urandom on demand). |
| SHA1PRNG        | Replace the instance: `new SecureRandom()` — the shim's default. |
| DRBG            | Call `instance.reseed()` (JDK 9+ API). |
| java.util.Random | Replace or call `setSeed(nanoTime() XOR forkIdHash)`. |

Without the shim, tenants have to do this themselves — the design
note and threat-model.md both call it out until the shim ships.

### 2. Fork notification (`NotifyFork { fork_id }`)

The host generates a fresh opaque ID for each fork. The guest agent
atomically replaces `/run/nanovm/fork_id` and logs the update without
printing the ID. Applications can watch this file for recovery events.
The Java starter polls it and writes a matching acknowledgment after
running the configured listeners.

### Optional guest wall-clock refresh

Set `NANOVM_AGENT_FORK_CLOCK=1` in the **guest agent's environment**
before capturing a new snapshot. This option applies only to the vsock
transport. Use a trusted host with a synchronized clock and a guest with
permission to set its own realtime clock. Keep the default mandatory
entropy seal enabled.

1. The opted-in agent answers a successful entropy mix with
   `EntropyMixedNeedsClock` and the actual byte count.
2. The host checks the count, samples Unix time in milliseconds and sends
   `NotifyForkAt` with the ID and time over the same connection.
3. The agent checks the ID, sets guest `CLOCK_REALTIME`, then publishes
   the fork ID. A failed update or missing time prevents publication
   and fails the restore under the mandatory seal.

The original `EntropyMixed` and `NotifyFork` exchange remains the default.
Upgrade the VMM worker before enabling the option in an updated guest.
An old worker rejects the new response under the mandatory seal.
Old guest images cannot request the refresh. Rebuild the guest and
recapture its snapshot. A successful restore alone does not establish
that an older guest synchronized its clock.

The sample precedes delivery and can lag by transport and scheduling
time. Wall time may jump in either direction. Use monotonic time for
durations. This option does not initialize boot time or synchronize
application timers, cached deadlines or existing connections.

## Host-side wiring

`post_fork_reseed` runs after the vCPU starts and the agent can communicate
over vsock. Guest code can execute before the notification. Gate external
work on the matching application acknowledgment or an equivalent readiness
check when recovery ordering matters.

### Fail-closed seal

`VmConfig::require_fork_entropy_seal` controls what happens when
the reseed RPCs do not complete. The default is `true` for every
tenant VM (and for every serde-decoded `VmConfig`, including
snapshots written before the field existed):

- **`true`** (default). A reseed failure aborts the restore.
  `restore()` tears down the half-started vCPU + runtime via
  `shutdown_runtime` and returns
  `VmError::Backend("post-fork entropy seal failed, restore
  aborted: …")`. The VM is never inserted into `inner.vms`, so
  no caller can interact with — exec into, read from, port-forward
  into — a fork whose seal did not land. This is what "G4 fails
  closed" means in practice.

  What the seal **does not** shrink is the pre-seal window
  itself. The vCPU is spawned before the reseed runs (the agent
  has to boot and connect out over vsock before the RPCs can
  land), so the guest kernel and any init that races the agent
  can still observe pre-snapshot bytes between vCPU start and
  the RPC completing. Narrowing that window is the job of the
  planned VMGenID virtio-mmio device (zero-RTT kernel-CRNG
  reseed, works without an agent) and of the `java-fork-hook`
  for userspace PRNGs. On failure the window is in fact *wider*
  than on the pre-PR non-fatal path — we wait for the full RPC
  timeout before tearing down — which is fine because the
  caller never sees the half-sealed VM.
- **`false`**. The reseed failure is logged loudly
  (`vm-kvm: WARNING post-fork reseed failed (opted out of
  seal): …`) and the VM is handed to the caller. Only safe for
  lab/benchmark harnesses that explicitly accept the risk — do
  not use for multi-tenant workloads.

A Prometheus counter and a structured log line that name the
failing seal are planned as a follow-up (today you only see the
error on the restore return and an `eprintln!` for the opt-out
path).

## Fork-latency effect

- `ReseedEntropy` RPC: one 32-byte request + one tiny response over
  an already-established vsock connection. The existing
  `rpc_oneshot` call budget is 30s; expected latency is dominated by
  the vsock interrupt round-trip, typically well under 1 ms.
- `NotifyFork` RPC: similar order of magnitude; one filesystem write
  in guest tmpfs.

**Unmeasured on real KVM.** Current e2e fork-many test runs without
vsock. We cannot report fork-latency delta numbers until snapshot +
vsock lands (follow-up `snapshot-vsock-state`). The design note is
clear that the sub-millisecond estimate is a prediction, not a
measurement.

## What needs a real KVM host to prove

- Actual per-fork latency delta with and without the reseed RPCs.
- That `/dev/urandom` reads post-reseed differ across two forks
  taken from the same snapshot. The simplest proof: fork snapshot
  twice, `cat /dev/urandom | head -c 64` in each via guest-agent
  Exec, confirm the bytes differ.
- That `/run/nanovm/fork_id` is observable from a JVM guest running
  as PID > 1 (initramfs-only guests are already covered by the
  guest-agent unit tests here).

## Out of scope for this PR

- VMGenID ACPI emulation (follow-up; cross-cuts firmware).
- Automatic re-roll of in-memory TLS session keys. Tenants must
  avoid snapshotting live outbound TLS, per §6.4.
- Java fork-listener shim (`clients/java-fork-hook`).
- Measured latency numbers (blocked on snapshot + vsock).

## What closing G4 for real takes

Today the production code path can't exercise either RPC, because
the snapshot path refuses VMs with a vsock device. Two options to
actually close the gap; we pick **one** and land it in its own PR.

**Option A: snapshot-with-vsock** (`snapshot-vsock-state` branch).
  - **What**: serialize `VsockDevice` state (virtqueues,
    established connection, pending rx bytes) during snapshot;
    restore it in `restore_runtime`. Reconnection to the
    guest-agent on fork still relies on the agent reconnecting
    out, so the serialized state is small. Lift the
    `vm.runtime.vsock.is_some()` early-return in `snapshot()`.
  - **Cost**: moderate. The vsock device-state surface is contained
    in `crates/virtio-vsock/`. Mostly serde + careful
    invalidation of host-side fd state across restore.
  - **Pros**: unlocks every other per-fork RPC too (write_file,
    exec, fork-id reads).
  - **Cons**: no benefit for guests that don't run the
    nanovm-agent (e.g. tenant images that only link the JVM shim
    later).

**Option B: VMGenID device.** Reviewed in detail in
[Appendix B](#appendix-b-vmgenid-defence-in-depth-scoping), below.
Short version: upstream Linux's `drivers/virt/vmgenid.c` binds via
ACPI on x86_64 (and via a device-tree node on arm64 since kernel
6.10). A pure virtio-mmio VMGenID is not consumed by any upstream
driver. For our x86_64 v1 target, VMGenID is either (B1) a small
out-of-tree guest kernel module we ship with the rootfs or (B2) a
minimal ACPI SSDT exposing `VM_Gen_Counter` to the stock driver.
Both are defence-in-depth and strictly smaller than Option A: they
reseed only the **kernel** CRNG, so the `NotifyFork` RPC does not
go away. Kept off the critical path until the laptop acceptance
checks for Option A slice 2 have passed.

**Recommended next step**: Option A, because (i) it's the smaller
delta against this PR (vsock plumbing is already in-tree,
virtio-rng/vmgenid is new code), and (ii) it unlocks both halves
of G4 (kernel reseed **and** fork_id notification) rather than
just the kernel half. Option B remains worth doing as a defense in
depth once A lands, since it closes the window on fork #1 where
the guest-agent hasn't yet connected.

Both options are tracked in separate follow-up branches; this PR
stays focused on the mechanism.

## Appendix B: VMGenID defence-in-depth scoping

Earlier drafts of this document described VMGenID as a "virtio-mmio
device with a 16-byte identifier register" and said the firmware
story was simple "because we don't go through ACPI". That was
wrong on two counts and we are recording the correction here so
the follow-up PRs start from the facts:

1. Linux's upstream `drivers/virt/vmgenid.c` binds in two ways
   today, and **virtio-mmio is not one of them**:
   - On x86_64 and arm64 with ACPI, it probes an ACPI device whose
     `_HID` is `VM_Gen_Counter` (`VMGENID` in some BIOSes),
     reads the 128-bit value through an `_ADR`-named buffer in
     guest-physical memory, and arms itself on the ACPI `Notify`
     opcode 0x80.
   - On arm64 without ACPI, since kernel 6.10 the driver also
     binds a device-tree node with
     `compatible = "microsoft,vmgenid"` under a reserved-memory
     region. (Patch series by Sudanl/Bchalios, 2024.)

   There is no virtio-mmio binding upstream, and writing one would
   not be a "tiny virtio device with no queue" — it would be a
   non-standard kernel driver that no tenant image would carry.

2. Our boot path emits neither ACPI tables nor a device-tree blob:
   we start Linux with the x86 boot protocol and a kernel command
   line, with `virtio-mmio.device=<size>@<base>:<irq>` entries
   driving device discovery. That works for virtio devices
   because the kernel's virtio-mmio stub parses the command line
   itself; it does not work for VMGenID, which the upstream
   driver only wires to ACPI (or DT on arm64).

Two concrete options that would actually land the defence:

**B1 — Out-of-tree guest kernel module (`nanovm-vmgenid.ko`).**
We ship a tiny kernel module in the rootfs that:

  - Binds a region we pass on the kernel command line
    (`nanovm_vmgenid=<base>`).
  - On `write_notify` from the host (an IRQ on a GSI we pick, or a
    poll of a single page), reads the new 16-byte id and calls
    `add_hwgenerator_randomness(id, 16, true)` and
    `add_device_randomness(id, 16)`, then posts a sysfs change
    event so userspace can re-seed.
  - Is dead code on any kernel that already has the upstream
    driver wired through other means, so having both is
    harmless.

  Pros: zero ACPI work. Full control over the ABI. No dependency
  on kernel ≥ 6.10 for arm64, and it also covers x86_64 where
  upstream still requires ACPI.

  Cons: tenant images that do not use our rootfs cannot carry it
  and will not benefit — same caveat as the guest agent today.
  Needs to be built for each supported guest kernel version.

**B2 — Minimal ACPI SSDT with `VM_Gen_Counter`.**
We synthesize a small SSDT blob at VM-create time that declares
an ACPI device named `VGID` with `_HID "VM_Gen_Counter"` and an
`_ADR` returning the guest-physical address of a 16-byte region
we own, and expose that blob plus a minimal FADT/RSDP through the
Linux ACPI table-override path (or by extending the x86 setup
header's `acpi_rsdp_addr` field used by stripped-down boot
protocols). On restore, the host writes the new id into the
region and uses KVM's APIC path (or an MMIO write that triggers
an SCI) to raise the ACPI `Notify` on the device.

  Pros: uses the stock upstream driver — any tenant Linux kernel
  ≥ 5.18 benefits.

  Cons: real ACPI table synthesis is new code for us (today we
  emit zero ACPI). It is strictly smaller than a full ACPI stack
  (one SSDT, one FADT entry, one RSDP), but it is still more
  scaffolding than B1. Also pulls us into the `_CRS` /
  reserved-memory story so the kernel doesn't try to use the
  region for anything else.

**Choice.** Start with B1 (`nanovm-vmgenid.ko` in the rootfs)
because it is honest about where we run today: we control the
guest image, the kernel-cmdline path is already how we discover
every other device, and we can land it without ACPI emulation.
Promote to B2 later, when either (i) tenants want to bring their
own kernel and image and ACPI becomes necessary, or (ii) we need
VMGenID on a configuration where we cannot build a custom module
for that kernel. Both are defence-in-depth behind Option A slice 2
(already shipped in PR #392) and the Java fork hook; neither is on
the critical path for the laptop acceptance checks.

**Scope of a first VMGenID PR.** No code shipped in this doc PR.
The first code PR is a host-side `crates/vmgenid/` that allocates
the 16-byte region, generates a fresh id on `on_restore`, and
raises a GSI edge; the kernel-module half of B1 lands in
`guest/vmgenid-module/` alongside, and the integration into
`restore()` in `vm-kvm` comes last. All three can land behind a
`vmgenid` cargo feature so the warm-fork path on main is
unaffected until the module and SSDT paths have both been
exercised on real KVM.

## 7. Userspace reseed gate (`FORK_HOOK_DONE`)

**Status.** Planned. The window between the kernel reseed (which
happens before the vCPU runs post-fork) and the Java hook's
userspace reseed (which runs on the next `ForkIdWatcher` poll,
default 50 ms) is a release blocker, not just a documented
limit: see `docs/threat-model.md` G4 and
`clients/java-fork-hook-spring-boot-starter/README.md` for the
reader-facing story.

### Why a gate, not a tighter poll

A tighter poll — or an inotify-based watcher — narrows the
window but cannot close it: the port proxy on the host still
binds strictly after `post_fork_reseed` returns, so the window
is the **minimum round-trip** from kernel reseed done → guest
userspace reseeder done. Only a confirmation signal from the
guest can gate port-bind on userspace completion. A tighter
poll is still worth doing; it just doesn't replace the gate.

### Shape

1. **Guest-agent RPC `NotifyForkHookDone { fork_id }`** (new).
   Host → guest is not involved; this is guest-initiated after
   the agent sees a `/run/nanovm/fork_hook_done` file whose
   content is the current `fork_id`. The ack file is written by
   `clients/java-fork-hook` **after** `SecureRandomReseeder.onFork`
   has returned for every registered `SecureRandom`.
2. **Engine wait loop.** `vm-kvm`'s `restore()` already calls
   `post_fork_reseed(&backend, &fork_id)` with the vsock channel
   it opened. After that returns, if
   `VmConfig::expect_fork_hook` is set, the engine waits for a
   matching `NotifyForkHookDone` on the same backend, with
   `VmConfig::fork_hook_timeout` (default 2 s) as the fail-closed
   deadline. Only then does the port-proxy bind loop at
   `vm-kvm/src/lib.rs:2738` run.
3. **Fail-closed on timeout.** Same shape as the kernel seal
   fail-closed: tear the runtime down, no VM in `inner.vms`,
   diagnostic naming `fork_hook_timeout`, `expect_fork_hook`,
   and the fork_id we were waiting on, so a caller can tell
   apart "hook wasn't wired up" from "hook crashed".

### Three details that are easy to get wrong

**a. Opt-in in the engine; on by default at every Java-facing
entry point (phase 4).**
`VmConfig::expect_fork_hook` defaults to `false` so a
`VmConfig::default()` call still works for lab harnesses
(nanovm-fork-bench unsafe-fast, existing boot tests). In phase 4
every Java-facing entry point will override to `true`:
- `nanovm-jvm-bench`, `nanovm-java-demo`
- `docs/java-cold-start-quickstart.md` worked examples
- the control-plane producer in `crates/control-plane/src/api.rs`
  (the one that today hard-codes `require_fork_entropy_seal: true`)

A new user getting a Java sandbox therefore gets the safe
route by default; they cannot accidentally run without the
gate.

**b. The confirmation carries `fork_id`.**
Without binding the ack to a fork id, a `/run/nanovm/fork_hook_done`
file that happens to live in the parent snapshot's
`/run` tmpfs could fire as soon as the Java hook's watcher
reads it in the fork, before the hook actually re-seeded in
the fork. The ack file's content is the current `fork_id` —
the string `nanovm-fork-<vm-id>` that the host already writes
into `/run/nanovm/fork_id` through `post_fork_reseed`. The
engine side verifies that the arriving
`NotifyForkHookDone.fork_id` matches the id it just set and
rejects (keeps waiting) any that do not. The starter also
removes any stale `fork_hook_done` on startup for defence in
depth.

**c. NativePRNG's buffer and mixer must be dropped, not just
re-seeded.** `SecureRandomReseeder` currently falls through to
`r.setSeed(fresh)` for `NativePRNG`; that re-seeds
`NativePRNG.RandomIO.mixRandom` (SHA1PRNG) but **does not clear
`nextBuffer`** (`src/java.base/unix/classes/sun/security/provider/NativePRNG.java`,
`ensureBufferValid`, `MAX_BUFFER_TIME = 100` ms). A fork whose
parent had just drawn from `/dev/urandom` therefore still
XORs bytes through that cached buffer for up to ~100 ms after
`setSeed` returns. The right fix is to drop the instance:
`SecureRandomReseeder.freshNativePRNG()` parallels
`freshSHA1PRNG()` / `freshDRBG()` and returns a fresh
`SecureRandom.getInstance("NativePRNG")`, whose `RandomIO`
holds an empty `nextBuffer` and a freshly-seeded `mixRandom`.
Registered instances that cannot be replaced (held by
third-party code) get both `setSeed()` and a "refreshed" flag,
and the reseeder logs once that the buffer could not be
cleared for that instance. The test case under
`clients/java-fork-hook/src/test/.../NativePRNGBufferTest.java`
asserts this directly: force a draw on an instance, re-seed it
with the current reseeder, then compare `nextBytes(n)` to what
the pre-reseed instance would have produced; must differ
across all `n` ≤ 128 bytes.

### Phases

1. **This PR.** Design (this section); scaffolding — add
   `VmConfig::expect_fork_hook` and `VmConfig::fork_hook_timeout`
   as unused fields with `#[serde(default)]`; wire the host
   side of `NotifyForkHookDone` through `vmm-ipc` as a
   recognised message with a no-op handler; no engine wait yet.
2. **Next PR.** Guest-agent side (watch
   `/run/nanovm/fork_hook_done`, send the RPC, retry on
   transport reset) + engine wait loop in `restore()` +
   fail-closed timeout.
3. **Next-next PR.** `SecureRandomReseeder.freshNativePRNG` +
   the buffer-regression test + starter wires the ack file
   write after `SecureRandomReseeder.onFork`.
4. **Then.** `--fork-mode safe` of `nanovm-jvm-bench` turns the
   gate on by default; `expect_fork_hook: true` propagates to
   `nanovm-java-demo`, `nanovm-jvm-bench`, and the
   control-plane producer.

After phase 4 the first-HTTP-200 measurement on the safe route
is meaningful. BENCHMARKS §5 and the README cold-start claim
move to those numbers; G4 moves to "mitigated".

