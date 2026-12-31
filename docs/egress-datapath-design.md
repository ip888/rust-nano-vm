# Egress datapath design

Companion to `docs/network-policy.md`. Decides which host-side
mechanism carries guest-originated packets off the host, under the
constraints of running strangers' code on a shared host.

## Scope

Only outbound TCP from guest to host or internet. Inbound (host →
guest port-forward) is unchanged; it already terminates at a
userspace listener on `127.0.0.1` via `TcpProxy`. ICMP and UDP are
out of scope for v1 — AI-agent workloads and Spring Boot run over
TCP; adding UDP later is a strictly additive module.

## Non-goals

- Transparent DNS hijacking. DNS allow-list entries are pre-resolved
  on the host by `crate::egress_gate::EgressGate`; the datapath
  never inspects DNS.
- TLS SNI inspection.
- QoS / per-flow fair queuing (`tc hfsc`). The v1 cap is a flat
  rate per sandbox.
- Blocking Tor exit-node lists or threat-intel feeds. Those feeds
  change hourly; they belong in the generated nft rules the
  operator layers on top, not here.

## Candidates considered

### A. Extend the userspace smoltcp backend with an egress proxy

Guest-originated TCP SYN frames enter smoltcp via `write_frame`.
Idea: inspect the frame, if the destination is outside the
host-side link-local range, hand it to a Rust worker that opens an
OS `TcpStream` to the real destination and bridges bytes with a
smoltcp socket in a half-NAT configuration.

- **Pros**: no `CAP_NET_ADMIN` on the host; no kernel nftables; the
  enforcement sits in the same process as `EgressGate` and
  `NetworkUsageCounters`, so it cannot be forgotten by a
  mis-configured operator; works in a Fly.io machine, the current
  prod substrate; teardown is just `Drop`.
- **Cons**: smoltcp was designed as an endpoint stack, not a
  router — adding an upstream-side dialer means parsing IP/TCP in
  our code, maintaining per-flow state tables alongside smoltcp's
  own, and reconciling the two TCP state machines on teardown.
  Edge cases (RST, half-open, retransmit before SYN-ACK,
  simultaneous open) are easy to get wrong. Easier to review a
  real kernel path than a bespoke NAT.
- **Fit**: good for a single-tenant demo, poor as the story we
  tell a public cloud security review.

### B. Linux TAP + nftables NAT (chosen)

Give each sandbox a TAP interface on the host (`nanovm-tap-<id>`),
put it in a per-sandbox veth/bridge pair with a `/30` private link,
and let the host kernel do the forwarding. The host-side nftables
rules (`vm_core::nftables_ruleset::generate_ruleset`) filter the
packets at the `forward` hook, the kernel's conntrack handles NAT.

- **Pros**: industry-standard (Firecracker, Cloud Hypervisor, Kata,
  QEMU all use this). The host kernel's TCP stack handles RST,
  half-open, retransmit, simultaneous open. nftables ruleset is
  auditable with `nft list ruleset`. `tc(8)` gives us bandwidth
  caps for free; `nft meter` gives connection-count caps. IPv6 is
  covered by the same inet-family table.
- **Cons**: requires `CAP_NET_ADMIN` on the host (jailer path
  needs it; a dropped-privilege VMM can still open the pre-created
  TAP fd). Fly.io machines run inside a container that *does*
  have CAP_NET_ADMIN on a per-machine basis; self-hosted KVM
  on the laptop or a bare-metal provider has it by default.
- **Fit**: good for a public cloud story, good for review, good
  for the laptop. The TAP backend already exists in
  `crates/virtio-net/src/tap.rs`; wiring it into `vm-kvm` is
  virtio-net sub-PR #D.

### C. BPF-LSM `socket_connect` hook

A kernel LSM hook that catches every `connect(2)` the guest process
tree makes and denies non-allow-listed destinations in-kernel.

- **Pros**: strongest guarantee for the DNS-rebinding TOCTOU case
  covered honestly in `docs/network-policy.md`.
- **Cons**: requires kernel ≥ 5.11, CAP_BPF, and either global or
  cgroup-pinned LSM state; not portable to all customer hosts; a
  guest process running under KVM is *not* a regular Linux
  process from the host's point of view, so LSM alone does not
  cover frames out of the vCPU's TCP stack.
- **Fit**: future defence in depth on top of B, not a replacement
  for B.

## Chosen approach — B

Reasons the TAP+nftables path wins for v1:

1. **Audit story.** "`sudo nft list ruleset`" vs "`please read
   crates/virtio-net/src/smoltcp_egress_nat.rs`" — the first is
   something any sysadmin can read, the second is a review bottleneck.
2. **TCP correctness.** The host kernel handles every edge case the
   bespoke NAT would have to re-implement.
3. **Caps.** `tc(8)` for bandwidth and `nft meter` for conn-count
   are standard tools; the ruleset generator already has the hook
   points to grow.
4. **Code already present.** `TapDevice` in `crates/virtio-net` is
   written; the only missing piece is the per-sandbox host-side
   bring-up / tear-down and the vm-kvm wiring.

## Lifecycle

```
                   +--- sandbox start ---+
                   |                     |
                   v                     v
  1. Allocate     2. ip link add         3. nft -f -
     sandbox id      nanovm-tap-<id>       (generated ruleset)
                     up                    load MUST succeed
                                           before step 4.
                   |                     |
                   v                     v
                   4. KVM worker spawns with TAP fd
                      (jailer retains CAP_NET_ADMIN only
                      long enough to open /dev/net/tun,
                      then drops before execve)
                   |
                   v
                   5. Guest runs. Ruleset enforces egress.
                      NetworkUsageCounters tick on each frame.
                   |
                   v
                   6. On sandbox stop, in this order:
                        a. kill the KVM worker
                        b. nft delete table inet nanovm_<id>
                        c. ip link del nanovm-tap-<id>
                        d. Metrics::fold_network_counters(org, c)
```

**Rule #1: a sandbox must not start with networking if step 3
fails.** The VMM worker is spawned only after `nft -f -` returns
exit code 0. A loaded-but-wrong ruleset is worse than a sandbox
that refuses to start, because the former lets the guest reach the
host network with no policy at all.

**Rule #2: teardown is unconditional.** The tear-down sequence runs
even when the sandbox crashed or was killed, so an orphan TAP or
nft table does not leak across restarts. Enforced by RAII on a
`TapSandboxGuard` whose `Drop` runs steps 6b and 6c; step 6d is
the per-tenant billing fold.

## Testing without KVM

The ruleset install/uninstall is independently testable in a
network namespace:

```bash
sudo ip netns add nanovm-test
sudo ip netns exec nanovm-test ip tuntap add dev nanovm-tap-99 mode tap
sudo ip netns exec nanovm-test ip link set nanovm-tap-99 up
cargo run --example gen_nft --quiet -- nanovm-tap-99 | \
    sudo ip netns exec nanovm-test nft -f -
sudo ip netns exec nanovm-test nft list ruleset
sudo ip netns exec nanovm-test nft delete table inet nanovm_abc123
sudo ip link del nanovm-tap-99
sudo ip netns del nanovm-test
```

Full end-to-end (guest actually tries to reach `169.254.169.254`
and fails) needs real KVM; one command goes to the "Verify real
KVM on the laptop" thread:

```bash
scripts/egress-e2e.sh /path/to/vmlinuz /path/to/rootfs.img
```

The script (to land with the implementation PR) spins up a nanovm
with `NetBackendChoice::Tap`, `curl`s the metadata URL from inside
the guest, and asserts the attempt was denied. The `nft` counters
show non-zero on the 169.254/16 drop rule afterwards.

## Implementation roadmap

Three PRs land this:

1. **Host-side plumbing module** — `crates/nanovm-netsetup` crate
   (or `vm-kvm::netsetup` sub-module) with a `NetworkSandbox` trait:
   - `create(policy, sandbox_id) -> Result<NetworkSandbox>`;
   - `tap_fd()` returning the already-opened `/dev/net/tun` fd;
   - `Drop` runs teardown.
   Implementation uses `std::process::Command` to shell out to
   `ip` and `nft`. Trait so tests inject a mock that records
   commands instead of running them. Fail-closed: any step that
   errors returns the error and the partial state is torn down.
2. **vm-kvm wiring** — pass the TAP fd into `KvmHypervisor` and
   select the `TapDevice` backend when `VmConfig::net_backend =
   Tap`. Plumb `NetworkSandbox` ownership into `VmHandle` so
   teardown runs in `Drop`. Extend the fold-counters hook to
   call `Metrics::fold_network_counters` on stop.
3. **Caps** — `tc(8)` for bandwidth, `nft meter` for conn-count.
   Ruleset generator grows two new emit helpers; the plumbing
   module runs `tc qdisc add` alongside `nft -f -`.

## Explicitly not in this document

- The TAP IP-address allocation plan (`/30` per sandbox from a
  pool? `/16` host subnet with one `/32` per sandbox?). The
  plumbing module owns that choice and ships with PR #1 above.
- Operator-side firewall around the host's egress (SNAT, cloud VPC
  egress rules). Those stay the operator's responsibility and are
  layered on top of the per-sandbox rules.
