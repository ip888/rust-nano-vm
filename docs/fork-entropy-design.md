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

Host generates a per-fork UUID and sends it as `fork_id`. The
guest-agent:

1. Writes it to `/run/nanovm/fork_id` (atomic replace via write-new +
   rename). Applications poll this file and re-seed their userspace
   PRNGs when it changes — the same pattern the Linux kernel's
   vmgenid netlink broadcast exposes, but as a filesystem artefact
   that any language runtime can read without a native binding.
2. Logs the new id to `/dev/kmsg` for host operator visibility.

A JVM integration shim (`clients/java-fork-hook` — follow-up PR) will
watch this file via `WatchService` and call
`SecureRandom.getInstanceStrong().generateSeed(0)` on change, plus
emit an application-level event that Spring Boot apps can observe
through a `@ForkListener` bean. Out of scope for this PR.

## Host-side wiring

A new `post_fork_reseed(backend, fork_id)` helper composes both
RPCs. `restore()` calls it after `spawn_vcpu_thread` — the guest
kernel has to boot and the agent has to connect out over vsock
before the RPCs can land, so running the call before the vCPU
thread would always hit the 15s connect timeout. The RPCs land in
the window before userspace does any long-lived read of
`/dev/{u,}random` or any `WatchService` poll of `/run/nanovm/fork_id`.
The snapshot path lifted its all-vsock refusal in PR #363 for
**quiescent** vsock devices (no established connection, no
pending I/O), so the hook now runs end-to-end on the common
"boot → snapshot before the agent connects → fork" path.
Live-connection snapshots are still refused pending Option A
slice 2.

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

**Option B: VMGenID virtio-mmio device** (`vmgenid-device` branch).
  - **What**: a tiny virtio-mmio device whose backing memory holds
    a 16-byte identifier. On restore the host writes a fresh id
    and raises its IRQ; Linux's `drivers/virt/vmgenid.c` consumes
    the write and reseeds the kernel CRNG with no userspace
    round-trip. Spec: Microsoft VMGenCounter; Linux driver as of
    5.18.
  - **Cost**: lower than A on paper — it's a one-register virtio
    device with no queue. The firmware/ACPI story is simpler for
    us because we don't go through ACPI (we're virtio-mmio +
    kernel cmdline), so we can expose the id directly on an MMIO
    region and bind the kernel driver by device-tree-style
    binding.
  - **Pros**: zero-RTT reseed, works even without the guest-agent.
  - **Cons**: only addresses the **kernel RNG** half of G4.
    Userspace Java PRNGs (SHA1PRNG, DRBG) still need the
    `NotifyFork` path, so the vsock RPC does not go away.

**Recommended next step**: Option A, because (i) it's the smaller
delta against this PR (vsock plumbing is already in-tree,
virtio-rng/vmgenid is new code), and (ii) it unlocks both halves
of G4 (kernel reseed **and** fork_id notification) rather than
just the kernel half. Option B remains worth doing as a defense in
depth once A lands, since it closes the window on fork #1 where
the guest-agent hasn't yet connected.

Both options are tracked in separate follow-up branches; this PR
stays focused on the mechanism.
