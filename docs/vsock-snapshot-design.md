# vsock snapshot: Firecracker-style transport reset (Option A, slice 2 take 2)

**Status: design, not landed.** Work started 2026-12-24 in the
"Finish fork secret protection" thread.

## Problem

Slice 1 of Option A (PR #363) made `snapshot()` work when the
vsock device is **quiescent** — no established connection, no
pending I/O, queue cursors at zero. The seal landed in PR #380
sits on top of that: a restored fork's `post_fork_reseed` RPCs
can only run through a vsock the backend knows how to rebuild.

The quiescence constraint also blocks the main cloud use case:
"fork a warm sandbox whose agent has already connected and is
serving exec RPCs". The agent connects on boot and keeps the
`ConnectionTable` non-empty from then on, so no post-boot
`POST /v1/vms/:id/snapshot` on such a VM succeeds. Without
closing this gap the `/sandbox/invoke` pre-warm pool cannot
snapshot a VM that has reached the "agent ready to serve" state.

## Options

### Option X (rejected) — full live-connection serialization

Serialize the whole vsock state at snapshot time: the
`ConnectionTable` state machines, the inbound / outbound packet
deques, the per-fork queue cursors, and the host-side
`VsockStream` fds. On restore, rebuild all of it in place.

Pros: a restored fork resumes mid-RPC; the caller never sees a
reset.

Cons:

- Large surface to serialize carefully: TCP-like window state,
  sequence numbers, half-close state, pending credit updates.
  Any drift between captured and restored state is a silent
  hang or, worse, a replayed host→guest packet.
- Each host-side fd (the Unix-domain socket the control plane
  read from and the vsock stream the agent connects to) has
  side effects — a "replay" means the host side may have
  already delivered or ack'd bytes the restored guest expects
  to see again.
- A single live host connection cannot sensibly continue in
  **many** forks anyway: the host picks one, every other fork
  sees a half-open socket. For a fork-many product this is
  approximate at best.

### Option Y (chosen) — transport reset, keep listeners

Drop every established vsock connection at snapshot time, keep
the listen sockets, and raise the virtio-vsock
`VIRTIO_VSOCK_EVENT_TRANSPORT_RESET` event on the guest's event
queue after restore. The guest kernel's `virtio_transport`
driver handles the event and closes all live sockets; the
agent's accept loop keeps the listener up and services the
host's reconnect.

Pros:

- Small, contained change. The state we serialize is the state
  slice 1 already serializes (listeners + transport registers)
  plus the one event the kernel already knows how to consume.
- No fragile "host fd replay" semantics. Whatever was in flight
  is cleanly dropped. The caller of an in-flight `exec_in_guest`
  gets a well-defined `VmError::Backend("… connection reset
  during snapshot")`.
- Matches Firecracker's documented behaviour (see
  `firecracker-microvm/firecracker` → `docs/snapshotting/snapshot-support.md`,
  §"Vsock device reset"): "vsock connections that are open when
  the snapshot is taken are closed, but existing vsock listen
  sockets in the guest still remain active".

Cons:

- An in-flight RPC does **not** survive the snapshot. For the
  cloud product this is fine — a snapshot of a VM in the middle
  of an exec is an operator action, not a tenant expectation.
- The agent needs to loop its connect-serve path (today it
  parks on first disconnect). Small, bounded change.

## Decision

Option Y. We keep the trust boundary of the on-disk snapshot
file narrow (only listener ports and transport MMIO registers,
no per-connection state) and match the behaviour of a mature
reference implementation.

## What has to change

### Host — `crates/virtio-vsock` + `crates/vm-kvm`

1. **Event queue plumbing.** Today queue 2 is "config-change
   events; unused" (`crates/virtio-vsock/src/device.rs:32`).
   Implement:
   - a host-side `inject_transport_reset(&mut self)` that
     writes the 4-byte `u32` payload
     `VIRTIO_VSOCK_EVENT_TRANSPORT_RESET = 0` to the next
     available descriptor on the event queue, bumps the used
     cursor, and raises the device IRQ with vring-notify
     semantics so `virtio_transport` picks it up.
   - Guest-driver-facing: no extra config space is needed; the
     event queue is part of the standard virtio-vsock device
     negotiation.
2. **Snapshot path.** `VsockDevice::is_quiescent` drops its
   `table.is_empty()` clause (it keeps the rx/tx cursor-at-zero
   and the "no pending I/O" clauses). At snapshot time, after
   `pause_and_take_state`, the snapshot path closes every live
   host-side connection and drops every entry from the
   `ConnectionTable`, leaving the listener set behind.
   Listeners are already captured by slice 1.
3. **Restore path.** `restore_runtime` rebuilds the device with
   `VsockDevice::from_snapshot` (listener ports restored), and
   as the last step before the vCPU runs, queues the pending
   `TRANSPORT_RESET` event so the guest kernel sees it on the
   first event-queue drain after resume.
4. **`post_fork_reseed` interaction.** After the transport
   reset, the agent will reconnect on its own; the host-side
   RPC's existing 15 s connect budget (`rpc_oneshot`) covers
   that window. No change to the seal.

### Guest agent — `crates/guest-agent`

5. **Reconnect loop.** `run_vsock_session` is a divergent
   `fn(_: u32) -> !`: a `TRANSPORT_RESET`-driven close lands the
   agent back in the outer `loop`, and a drained connect budget
   sleeps 5 s before retrying — never parking, never returning.
   The guarantee that the agent never exits PID 1 is enforced
   by the `-> !` return type and the `run_vsock_session_does_not_park_on_drained_budget`
   regression guard in `crates/guest-agent/tests/vsock_retry_forever.rs`.

### Tests (behind `kvm` feature, laptop-side)

6. Snapshot a VM whose agent is already connected, run an
   `exec_in_guest` on a fork of that snapshot. The call must
   succeed; the second fork must see a different `/dev/urandom`
   than the first (this is the `two_forks_see_different_urandom_bytes`
   case in `g4_fork_entropy_seal_boot.rs`, which unblocks once
   this ships — the `#[ignore]` and the refusal `panic!` come
   off together).
7. An `exec_in_guest` call that is **in flight** at snapshot
   time must fail cleanly on the caller with a reset-style
   error, not hang. This is a separate test; add it alongside
   (6).

## What we rely on the guest kernel for

- `drivers/vhost/vsock.c` /
  `drivers/vhost/virtio_transport_common.c` have handled
  `VIRTIO_VSOCK_EVENT_TRANSPORT_RESET` since Linux 4.19
  (`virtio_transport_reset_no_sock`). Our v1 target is 5.10+
  (Ubuntu 22.04 LTS), so every kernel we ship against supports
  the event.
- The driver closes all live sockets but keeps listen sockets
  open; the agent's `socket(…).bind(…).listen(…)` survives.

The laptop verification step **must** confirm this: boot the
tiny-kernel image, snapshot while the agent is connected,
restore, confirm the agent reconnects and serves a fresh
`exec_in_guest`. If the kernel we actually ship does not
service the event, the test fails loudly rather than returning
a half-broken fork.
