# Guest network policy

**Developer preview.** This is a policy design and component guide.
The presence of a classifier, TAP attachment or generated firewall
rules does not establish end-to-end guest egress isolation. Use trusted
workloads only. No recipe here qualifies an untrusted multi-tenant service.

## Scope and threat model

The target threat model assumes untrusted guest code. A single
mis-scoped egress path is enough to:

- read cloud instance metadata (`169.254.169.254`,
  `100.100.100.200`, `fd00:ec2::254`) and lift an IAM token,
- reach the host's management APIs, the container runtime bridge,
  or another tenant's sandbox on the same node (RFC 1918 and ULA
  ranges),
- send unauthenticated SMTP from the operator's IP space and get
  the whole range listed on spam block-lists within hours,
- amplify DNS/NTP traffic through broadcast and multicast,
- reach link-local services (`fe80::/10`) that expose host sockets
  without any further authentication.

The guest kernel is assumed to be fully compromised — the policy is
enforced **on the host**, never inside the guest.

## Current state (2026-12)

Production uses the userspace `virtio-net` backend on `smoltcp`
(`crates/virtio-net/src/smoltcp_backend.rs`). This backend runs a
single in-process TCP/IP stack on the host side of the virtio-net
link; it has **no route to the real host network**. In practical
terms, a guest today can reach:

- the host-side smoltcp instance's echo listener on `169.254.0.1`
  (default port `8080`), and
- any TCP client socket the host explicitly opens *from the host
  side* via `SmoltcpBackend::open_client_socket`.

A guest *cannot* reach arbitrary host IPs, cloud metadata, other
tenants, or the internet through the shipping backend, because no
NAT, TAP, bridge or forwarding path exists today. The TAP backend
(`crates/virtio-net/src/tap.rs`) is the planned real-egress path,
documented in `crates/virtio-net/README.md` as sub-PR #D — not yet
wired into `vm-kvm`.

This document and the matching `GuestNetworkPolicy` type lock the
default-deny invariant into the API surface *before* real egress
exists, so the planned TAP/NAT path cannot ship without consulting
the policy.

## Policy model

The policy has four axes:

1. **Hard block-list** — a fixed set of destinations that must never
   be reachable, regardless of how the allow-list is configured.
2. **Port block-list** — outbound TCP ports blocked by default (SMTP
   family: 25, 465, 587).
3. **Allow-list** — a list of CIDR ranges or DNS names the operator
   has explicitly permitted.
4. **Resource caps** — per-sandbox bandwidth and concurrent
   connection counts.

The classifier in `GuestNetworkPolicy::classify` applies them in
that order: hard block, port block, then allow-list. A
misconfigured allow-list entry pointing at `127.0.0.1` or
`169.254.169.254` cannot override the hard block.

### Hard block-list

Enforced for both IPv4 and IPv6:

| Category                | Range                                           |
|-------------------------|-------------------------------------------------|
| Host loopback           | `127.0.0.0/8`, `::1/128`                        |
| Link-local              | `169.254.0.0/16`, `fe80::/10`                   |
| Cloud metadata (extra)  | `100.100.100.200/32` (Alibaba)                  |
| RFC 1918 / ULA          | `10/8`, `172.16/12`, `192.168/16`, `fc00::/7`   |
| Carrier-grade NAT       | `100.64.0.0/10`                                 |
| Multicast / broadcast   | `224.0.0.0/4`, `255.255.255.255`, `ff00::/8`    |
| Unspecified             | `0.0.0.0/8`, `::`                               |
| Documentation           | `192.0.2/24`, `198.51.100/24`, `203.0.113/24`, `2001:db8::/32` |
| Reserved (class E)      | `240.0.0.0/4`                                   |

`fd00:ec2::254` (AWS IMDSv2 over IPv6) falls under the ULA rule and
is blocked by construction.

IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d`) are classified by
their embedded IPv4, so `::ffff:127.0.0.1` is blocked.

### Port block-list

SMTP ports (25, 465, 587) are blocked by default. Operators may
remove ports from the list for a specific sandbox, but this must be
an explicit opt-in — the defaults do not permit spam relaying.

### Allow-list

Three entry shapes, all honoured by `GuestNetworkPolicy::classify`:

- `Ipv4Cidr { addr, prefix, ports }` — IPv4 CIDR, optional port
  filter (empty = any).
- `Ipv6Cidr { addr, prefix, ports }` — IPv6 CIDR, optional port
  filter.
- `DomainName { name, reresolve_secs, ports }` — DNS name resolved
  **on the host side** at connect time.

#### DNS handling in the policy gate

DNS allow-list entries are resolved by the host, not the guest. The
host re-resolves at most every `reresolve_secs` seconds (0 = every
connect). Each resolved address is re-checked against
`is_hard_blocked` before the connect is permitted, so a short-TTL
rebind to `127.0.0.1`, `169.254.169.254` or an RFC 1918 address is
rejected at the final gate even if the hostname was allow-listed.

What this scheme **cannot** do:

- Fully prevent DNS rebinding for domains the operator does not
  control. An attacker owning `evil.example` can serve a legitimate
  public A record on the first lookup, then flip to any public IP
  the operator *has* allow-listed by CIDR. If the attacker also
  owns that IP (e.g. an EC2 lease on a previously-allow-listed /24
  cloud range), the gate passes.
- Guarantee TOCTOU safety on the actual connect. The resolver
  checks the IP; the connect then happens on that IP. Between those
  two steps nothing in userspace can intervene without a kernel
  hook (a BPF LSM `socket_connect` hook is the right long-term
  tool).

Operators who need stronger guarantees must allow-list by CIDR only
and run their own TLS SNI check on the egress proxy.

### Resource caps

The following describes host-side policy intent. Verify installation
on the actual guest interface before relying on any limit.

- `bandwidth_bytes_per_sec: Option<u64>` — per-sandbox outbound
  rate limit, enforced by a host-side `tc qdisc tbf` on the TAP
  interface. `None` = no cap. For public multi-tenant use, the
  operator must apply a default (billing-compatible fair-share).
  The qdisc is installed by `NetworkSandbox::create` after the
  TAP is up and is removed implicitly by `ip link del` at teardown.
- `max_connections: Option<u32>` — per-sandbox concurrent TCP
  connection ceiling, enforced by an in-chain
  `ct state new ct count over N drop` rule. Needs nftables ≥ 0.9.6
  on the host. Placed before the allow-list so an allow-listed
  destination also obeys the cap.
- `new_tcp_conns_per_sec: Option<u32>` — per-sandbox cap on the
  rate of **new** outbound TCP connections, enforced by an in-chain
  `ct state new limit rate over N/second drop` rule. Protects the
  host NAT state table from a fan-out burst from one sandbox.
  Placed *before* the allow-list in the generated chain, so an
  allow-listed destination also obeys the cap.

## Enforcement points and current evidence

- [GuestNetworkPolicy](../crates/vm-core/src/net_policy.rs) classifies
  destinations. [EgressGate](../crates/vm-core/src/egress_gate.rs)
  provides a host resolver and policy decisions for callers that use it.
- [NetworkSandbox](../crates/vm-core/src/host_netsetup.rs) manages a
  host interface and rules. The [nftables generator](../crates/vm-core/src/nftables_ruleset.rs)
  translates policy into a ruleset. Verify the actual interface name in
  the session instead of assuming a prefix.
- [The KVM backend](../crates/vm-kvm/src/lib.rs) supports attaching an
  existing TAP. Attachment alone gives no guarantee that the host has
  configured a policy for that interface or that the policy follows a fork.
- [The namespace test](../crates/vm-core/tests/host_netsetup_netns.rs)
  and [egress script](../scripts/egress-e2e.sh) exercise host setup.
  Check prerequisites and skip messages. Neither proves guest traffic
  traversed the intended path.

## Usage counters

`NetworkUsageCounters` exposes four atomic counters per sandbox
for [control-plane metrics](../crates/control-plane/src/metrics.rs).

- `tx_bytes` — bytes sent by the guest.
- `rx_bytes` — bytes delivered to the guest.
- `connections_opened` — successful outbound TCP opens.
- `blocked_by_policy` — refused connection attempts.

All operations are lock-free `Relaxed` fetch-adds. Billing may see
a slightly stale value under contention; that is deliberate (the
exact total is not security-relevant, and the counters are
monotonically increasing).

## IPv6 status

The policy type classifies IPv6 as fully as IPv4: loopback,
link-local, ULA, multicast, documentation, IPv4-mapped. Any
enforcement point that handles IPv4 must also handle IPv6 — the
canonical failure mode on a mis-configured firewall is "IPv4
blocked, IPv6 wide open". The same test battery
(`crates/vm-core/src/net_policy.rs` `#[test]` module) covers both.

## Non-goals

- Egress billing (bytes × price): the counters support this but the
  pricing policy lives in `crates/control-plane`.
- TLS SNI inspection: out of scope for this layer; an operator who
  needs it runs a MITM proxy upstream of the nanovm NIC.
- QoS / DSCP shaping: `bandwidth_bytes_per_sec` is a flat cap, not
  per-flow fair queuing.
- Block Tor exit lists or threat-intel feeds: those feeds change
  hourly; keeping them in the policy type is the wrong abstraction.
  Operators who need them inject them into the nftables rules
  generated downstream.

## Remaining acceptance work

1. Trace each supported network backend through create, restore and fork.
   Confirm policy installation before guest execution. Fail closed on
   missing attachment or partial setup.
2. On a qualified isolated host, use controlled test destinations to
   verify allowed and denied IPv4 and IPv6 flows and resource caps.
   Record the selected backend, interface, effective policy and observed
   counters for each independent guest.
3. Confirm accounting boundaries and cleanup on stop, cancellation and
   failed setup. Inspect and remove only owned resources in the same
   network namespace where they were created.
