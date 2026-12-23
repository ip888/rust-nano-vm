# Fork-time entropy and secret rotation (G4)

**Status:** initial design. Lands in increments; this document covers
the first slice (proto + guest-agent) and the host-side plumbing stub.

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
field of a new `ReseedEntropy` request. The guest-agent writes those
bytes to `/dev/urandom`. The kernel mixes them into the pool;
subsequent reads of `/dev/{u,}random` are no longer byte-identical
across forks sharing the same pre-fork pool state.

Trade-off vs. `RNDADDENTROPY` ioctl on `/dev/random` (which credits
entropy to the pool counter): writing to `/dev/urandom` is a plain
`write(2)` with no ioctl and no `CAP_SYS_ADMIN` dependency, and it
preserves the guest-agent's `#![forbid(unsafe_code)]`. The entropy
credit distinction only affects blocking behaviour of `/dev/random`
during early boot, which does not apply to a restored snapshot.
See `random(4)`: "Writing to /dev/random or /dev/urandom will update
the entropy pool with the data written, but will not result in a
higher entropy count." Security guarantee is identical: the kernel
CRNG state is updated with the fresh bytes and cannot be predicted
from pre-fork state.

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
`/dev/{u,}random` or any `WatchService` poll of `/run/nanovm/fork_id`. Today the snapshot path refuses
VMs with a vsock device (lib.rs:1987-1992) so the call is a no-op in
production, but the code path is in place for when that restriction
lifts (planned alongside vsock device-state capture).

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
