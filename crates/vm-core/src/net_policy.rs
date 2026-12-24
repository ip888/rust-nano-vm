//! Guest network policy: the single source of truth for what a
//! sandbox VM is allowed to reach on the host network.
//!
//! # Why this type exists
//!
//! `rust-nano-vm` runs untrusted code for strangers. Any future
//! egress path — the planned TAP+NAT backend (`virtio-net` sub-PR
//! #D), a host-side outbound proxy, or an operator-managed CNI —
//! must consult the *same* policy to answer "may this guest reach
//! that destination?". Centralising the rules here avoids the
//! "two implementations, one of them wrong" failure mode.
//!
//! The default is **deny-all egress**. Every operator opts in to a
//! concrete allow-list per sandbox. The classifier below additionally
//! hard-blocks a fixed set of destinations and ports that must *never*
//! be reachable, even if a misconfigured allow-list lists them.
//!
//! # Current state of enforcement (2026-12)
//!
//! Enforcement is *not yet wired* in the shipping smoltcp backend:
//! the userspace stack has no route to the real host network, so a
//! guest cannot reach anything beyond the host-side smoltcp instance
//! today. This module locks the invariant in the type system before
//! egress exists, so the TAP/NAT path cannot ship without consulting
//! the policy. See `docs/network-policy.md` for the full design and
//! the enforcement roadmap.
//!
//! # DNS and rebinding (honest statement)
//!
//! An allow-list entry may name a DNS name. Any such entry is
//! resolved on the host side at connect time, never trusted to the
//! guest's resolver. A re-resolution interval is stored alongside the
//! name so the host can refresh periodically. **This design cannot
//! fully defeat DNS rebinding** for domains the operator does not
//! control: an attacker who owns `evil.example` can return a
//! short-TTL private-range answer and flip to a host IP between the
//! operator's resolve and the guest's connect. The hard block-list
//! in [`BlockReason`] catches the *destination* of such a rebind
//! (loopback, link-local, metadata, private ranges) even when the
//! name was allowed. Operators who need stronger guarantees must
//! allow-list by CIDR only.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// A single destination a sandbox is allowed to reach.
///
/// Carries no implicit port restriction — port filtering is a
/// separate axis (see [`GuestNetworkPolicy::blocked_ports`] and
/// the per-entry [`AllowedDestination::ports`] field).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(tag = "kind", rename_all = "snake_case"))]
pub enum AllowedDestination {
    /// IPv4 CIDR, e.g. `203.0.113.0/24`.
    Ipv4Cidr {
        /// Network address.
        addr: Ipv4Addr,
        /// Prefix length, 0..=32.
        prefix: u8,
        /// Destination ports (empty = any).
        #[cfg_attr(feature = "serde", serde(default))]
        ports: Vec<u16>,
    },
    /// IPv6 CIDR, e.g. `2001:db8::/32`.
    Ipv6Cidr {
        /// Network address.
        addr: Ipv6Addr,
        /// Prefix length, 0..=128.
        prefix: u8,
        /// Destination ports (empty = any).
        #[cfg_attr(feature = "serde", serde(default))]
        ports: Vec<u16>,
    },
    /// DNS name, re-resolved on the host side at connect time.
    ///
    /// The resolved address is then *re-checked* against
    /// [`is_hard_blocked`] so a rebind-to-metadata attack is denied
    /// even if the name was allowed. See the module doc for the
    /// honest limits of this defence.
    DomainName {
        /// The host name, e.g. `api.example.com`.
        name: String,
        /// Minimum interval between re-resolutions, seconds.
        /// 0 = resolve on every connect.
        #[cfg_attr(feature = "serde", serde(default))]
        reresolve_secs: u64,
        /// Destination ports (empty = any).
        #[cfg_attr(feature = "serde", serde(default))]
        ports: Vec<u16>,
    },
}

impl AllowedDestination {
    /// True when `ip` and `port` are permitted by this entry.
    /// A DNS entry matches only after its host-side resolver has
    /// pre-registered the resolved IP via a separate call (not in
    /// this module); the raw enum value by itself does not match an
    /// IP.
    pub fn matches_ip(&self, ip: IpAddr, port: u16) -> bool {
        let ports_ok = |ports: &[u16]| ports.is_empty() || ports.contains(&port);
        match (self, ip) {
            (
                Self::Ipv4Cidr {
                    addr,
                    prefix,
                    ports,
                },
                IpAddr::V4(v4),
            ) => ipv4_in_cidr(v4, *addr, *prefix) && ports_ok(ports),
            (
                Self::Ipv6Cidr {
                    addr,
                    prefix,
                    ports,
                },
                IpAddr::V6(v6),
            ) => ipv6_in_cidr(v6, *addr, *prefix) && ports_ok(ports),
            // DomainName entries are matched by the resolver layer,
            // not here.
            (Self::DomainName { .. }, _) => false,
            _ => false,
        }
    }
}

/// Why a destination is blocked by [`GuestNetworkPolicy::classify`].
///
/// Kept as an enum (not a bool) so audit logs record *why* a
/// connection was refused — critical for debugging allow-list
/// mistakes and for billing dashboards that surface blocked counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum BlockReason {
    /// Host loopback (`127.0.0.0/8` or `::1/128`).
    HostLoopback,
    /// IPv4 link-local (`169.254.0.0/16`) or IPv6 link-local
    /// (`fe80::/10`). This covers the cloud metadata service
    /// (`169.254.169.254`) by construction.
    LinkLocal,
    /// A known cloud instance-metadata IP that is *not* in the
    /// link-local range (e.g. Alibaba's `100.100.100.200`).
    Metadata,
    /// RFC1918 IPv4 private (`10/8`, `172.16/12`, `192.168/16`) or
    /// IPv6 ULA (`fc00::/7`). Default-blocked because another
    /// tenant's sandbox, the host's management plane and the
    /// container runtime's own bridges all live in these ranges.
    PrivateRange,
    /// IPv4 carrier-grade NAT (`100.64.0.0/10`). Shared by cloud
    /// providers for internal plumbing.
    CarrierGradeNat,
    /// Multicast (`224.0.0.0/4`, `ff00::/8`) or broadcast
    /// (`255.255.255.255`).
    MulticastOrBroadcast,
    /// `0.0.0.0/8` or `::/128` — unspecified / "this network".
    Unspecified,
    /// Documentation ranges (`192.0.2.0/24`, `198.51.100.0/24`,
    /// `203.0.113.0/24`, `2001:db8::/32`). Should never show up in
    /// production.
    Documentation,
    /// A reserved IANA range not covered by the categories above
    /// (e.g. `240.0.0.0/4` class E).
    Reserved,
    /// The destination IP is itself allowed but the port is on
    /// [`GuestNetworkPolicy::blocked_ports`].
    BlockedPort,
    /// The destination is not on the sandbox's allow-list
    /// (default-deny).
    NotOnAllowList,
}

/// Outbound TCP port numbers blocked by default.
///
/// SMTP submission ports are included because an open outbound
/// SMTP relay is the single most common way a public sandbox gets
/// a tenant's provider IPs listed on spam block-lists within hours
/// of launch.
pub const DEFAULT_BLOCKED_PORTS: &[u16] = &[
    25,  // SMTP
    465, // SMTPS (implicit TLS)
    587, // SMTP submission
];

/// Policy governing guest-originated network traffic.
///
/// The default (`GuestNetworkPolicy::default`) is **deny-all**:
/// empty allow-list, all default-blocked ports blocked, no bandwidth
/// or connection quota set (callers must apply operator defaults).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct GuestNetworkPolicy {
    /// Destinations this sandbox may reach. Empty = deny all egress.
    #[cfg_attr(feature = "serde", serde(default))]
    pub allow_destinations: Vec<AllowedDestination>,

    /// Outbound TCP ports blocked regardless of allow-list.
    /// Defaults to [`DEFAULT_BLOCKED_PORTS`]. The port block-list is
    /// TCP-only in scope; UDP enforcement, if ever added, must grow
    /// a separate axis — a UDP/53 flow to a public resolver would
    /// otherwise be classified only by the IP block-list.
    #[cfg_attr(feature = "serde", serde(default = "default_blocked_ports"))]
    pub blocked_ports: Vec<u16>,

    /// Per-sandbox outbound bandwidth cap in bytes per second.
    /// `None` = no cap (operator policy must supply one for public
    /// production use).
    #[cfg_attr(feature = "serde", serde(default))]
    pub bandwidth_bytes_per_sec: Option<u64>,

    /// Maximum concurrent outbound TCP connections per sandbox,
    /// enforced through `ct count` on conntrack entries. `None` =
    /// no cap. (Not yet wired into the nftables generator — the
    /// in-chain enforcement lives alongside the TAP datapath.)
    #[cfg_attr(feature = "serde", serde(default))]
    pub max_connections: Option<u32>,

    /// Maximum rate of **new** outbound TCP connections per second,
    /// enforced through an in-chain `ct state new` rate rule
    /// (nftables `limit rate over N/second`). `None` = no cap.
    /// Separate from [`Self::max_connections`]: rate caps the churn,
    /// `max_connections` caps the steady-state footprint.
    #[cfg_attr(feature = "serde", serde(default))]
    pub new_tcp_conns_per_sec: Option<u32>,
}

#[cfg(feature = "serde")]
fn default_blocked_ports() -> Vec<u16> {
    DEFAULT_BLOCKED_PORTS.to_vec()
}

impl Default for GuestNetworkPolicy {
    fn default() -> Self {
        Self {
            allow_destinations: Vec::new(),
            blocked_ports: DEFAULT_BLOCKED_PORTS.to_vec(),
            bandwidth_bytes_per_sec: None,
            max_connections: None,
            new_tcp_conns_per_sec: None,
        }
    }
}

impl GuestNetworkPolicy {
    /// Decide whether `(ip, port)` may be reached.
    ///
    /// Order: hard block-list first (so a misconfigured allow-list
    /// cannot override the loopback / metadata / private-range
    /// deny), then port block-list, then allow-list. Returns `None`
    /// when the destination is permitted; returns `Some(reason)`
    /// otherwise. The reason feeds both operator audit logs and the
    /// usage counters billing reads.
    pub fn classify(&self, ip: IpAddr, port: u16) -> Option<BlockReason> {
        if let Some(reason) = is_hard_blocked(ip) {
            return Some(reason);
        }
        if self.blocked_ports.contains(&port) {
            return Some(BlockReason::BlockedPort);
        }
        if self
            .allow_destinations
            .iter()
            .any(|dest| dest.matches_ip(ip, port))
        {
            return None;
        }
        Some(BlockReason::NotOnAllowList)
    }

    /// Convenience: `true` when the destination is reachable.
    pub fn permits(&self, ip: IpAddr, port: u16) -> bool {
        self.classify(ip, port).is_none()
    }
}

/// Classify `ip` against the destinations that must *never* be
/// reachable from a sandbox, regardless of allow-list configuration.
///
/// Used both inside [`GuestNetworkPolicy::classify`] and by the
/// DNS-resolver layer after a rebind-safe re-resolve.
pub fn is_hard_blocked(ip: IpAddr) -> Option<BlockReason> {
    match ip {
        IpAddr::V4(v4) => classify_v4(v4),
        IpAddr::V6(v6) => classify_v6(v6),
    }
}

fn classify_v4(v4: Ipv4Addr) -> Option<BlockReason> {
    let o = v4.octets();
    // Order is load-bearing: multicast/broadcast must precede the
    // class-E reserved check so 255.255.255.255 classifies as
    // broadcast, not reserved; the Alibaba metadata /32 must
    // precede CGNAT so 100.100.100.200 classifies as Metadata, not
    // CarrierGradeNat (the /32 sits inside 100.64/10's parent /8
    // but outside the /10 — kept explicit for future-proofing if
    // the cloud provider ever renumbers into CGNAT).
    if v4.is_unspecified() || o[0] == 0 {
        return Some(BlockReason::Unspecified);
    }
    if v4.is_loopback() {
        return Some(BlockReason::HostLoopback);
    }
    if v4.is_link_local() {
        return Some(BlockReason::LinkLocal);
    }
    if v4 == Ipv4Addr::new(100, 100, 100, 200) {
        return Some(BlockReason::Metadata);
    }
    // Carrier-grade NAT, RFC 6598: 100.64.0.0/10.
    if o[0] == 100 && (o[1] & 0b1100_0000) == 0b0100_0000 {
        return Some(BlockReason::CarrierGradeNat);
    }
    if v4.is_private() {
        return Some(BlockReason::PrivateRange);
    }
    if v4.is_multicast() || v4.is_broadcast() {
        return Some(BlockReason::MulticastOrBroadcast);
    }
    if v4.is_documentation() {
        return Some(BlockReason::Documentation);
    }
    // Class E 240.0.0.0/4 (reserved, future use).
    if o[0] >= 240 {
        return Some(BlockReason::Reserved);
    }
    None
}

fn classify_v6(v6: Ipv6Addr) -> Option<BlockReason> {
    if v6.is_unspecified() {
        return Some(BlockReason::Unspecified);
    }
    if v6.is_loopback() {
        return Some(BlockReason::HostLoopback);
    }
    let seg = v6.segments();
    // Link-local fe80::/10.
    if (seg[0] & 0xffc0) == 0xfe80 {
        return Some(BlockReason::LinkLocal);
    }
    // ULA fc00::/7 (fc00::/8 + fd00::/8), covers kube/docker ranges
    // and the AWS IMDSv2 IPv6 metadata address fd00:ec2::254.
    if (seg[0] & 0xfe00) == 0xfc00 {
        return Some(BlockReason::PrivateRange);
    }
    // Multicast ff00::/8.
    if (seg[0] & 0xff00) == 0xff00 {
        return Some(BlockReason::MulticastOrBroadcast);
    }
    // Documentation 2001:db8::/32.
    if seg[0] == 0x2001 && seg[1] == 0x0db8 {
        return Some(BlockReason::Documentation);
    }
    // IPv4-mapped (::ffff:a.b.c.d) — classify by the v4 half so
    // a mapped loopback is caught.
    if let Some(mapped) = v6.to_ipv4_mapped() {
        return classify_v4(mapped);
    }
    None
}

fn ipv4_in_cidr(ip: Ipv4Addr, net: Ipv4Addr, prefix: u8) -> bool {
    // A prefix past /32 is a constructor bug — fail loudly in debug
    // builds so the mistake surfaces in tests rather than as a
    // silent deny in production.
    debug_assert!(prefix <= 32, "ipv4 prefix past /32: {prefix}");
    if prefix > 32 {
        return false;
    }
    if prefix == 0 {
        return true;
    }
    let mask: u32 = (!0u32) << (32 - prefix);
    (u32::from(ip) & mask) == (u32::from(net) & mask)
}

fn ipv6_in_cidr(ip: Ipv6Addr, net: Ipv6Addr, prefix: u8) -> bool {
    debug_assert!(prefix <= 128, "ipv6 prefix past /128: {prefix}");
    if prefix > 128 {
        return false;
    }
    if prefix == 0 {
        return true;
    }
    let ip_bits = u128::from(ip);
    let net_bits = u128::from(net);
    let mask: u128 = (!0u128) << (128 - prefix);
    (ip_bits & mask) == (net_bits & mask)
}

/// Atomic usage counters for one sandbox's egress traffic.
///
/// The control plane's billing loop reads these; the fast path (the
/// future TAP/NAT datapath) increments them. All operations are
/// lock-free `Relaxed` adds — the counters are monotonically
/// increasing and a reader seeing a slightly stale value is
/// harmless.
#[derive(Debug, Default)]
pub struct NetworkUsageCounters {
    tx_bytes: std::sync::atomic::AtomicU64,
    rx_bytes: std::sync::atomic::AtomicU64,
    connections_opened: std::sync::atomic::AtomicU64,
    blocked_by_policy: std::sync::atomic::AtomicU64,
}

impl NetworkUsageCounters {
    /// Bytes sent by the guest (host-side measurement).
    pub fn tx_bytes(&self) -> u64 {
        self.tx_bytes.load(std::sync::atomic::Ordering::Relaxed)
    }
    /// Bytes delivered to the guest (host-side measurement).
    pub fn rx_bytes(&self) -> u64 {
        self.rx_bytes.load(std::sync::atomic::Ordering::Relaxed)
    }
    /// Count of outbound TCP connections the guest has opened.
    pub fn connections_opened(&self) -> u64 {
        self.connections_opened
            .load(std::sync::atomic::Ordering::Relaxed)
    }
    /// Count of connection attempts refused by policy.
    pub fn blocked_by_policy(&self) -> u64 {
        self.blocked_by_policy
            .load(std::sync::atomic::Ordering::Relaxed)
    }
    /// Record `n` bytes sent by the guest.
    pub fn add_tx(&self, n: u64) {
        self.tx_bytes
            .fetch_add(n, std::sync::atomic::Ordering::Relaxed);
    }
    /// Record `n` bytes delivered to the guest.
    pub fn add_rx(&self, n: u64) {
        self.rx_bytes
            .fetch_add(n, std::sync::atomic::Ordering::Relaxed);
    }
    /// Record one allowed outbound connection.
    pub fn record_connection_opened(&self) {
        self.connections_opened
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    /// Record one refused outbound connection.
    pub fn record_blocked(&self) {
        self.blocked_by_policy
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_policy_denies_all_public_destinations() {
        let p = GuestNetworkPolicy::default();
        // Default-deny: a routable public address is still blocked
        // because the allow-list is empty.
        assert_eq!(
            p.classify(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), 443),
            Some(BlockReason::NotOnAllowList)
        );
    }

    #[test]
    fn hard_blocks_cover_loopback_v4_and_v6() {
        assert_eq!(
            is_hard_blocked(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))),
            Some(BlockReason::HostLoopback)
        );
        assert_eq!(
            is_hard_blocked(IpAddr::V6(Ipv6Addr::LOCALHOST)),
            Some(BlockReason::HostLoopback)
        );
    }

    #[test]
    fn hard_blocks_cover_cloud_metadata() {
        // AWS / GCP / Azure / Oracle: 169.254.169.254.
        assert_eq!(
            is_hard_blocked(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254))),
            Some(BlockReason::LinkLocal)
        );
        // Alibaba Cloud: 100.100.100.200.
        assert_eq!(
            is_hard_blocked(IpAddr::V4(Ipv4Addr::new(100, 100, 100, 200))),
            Some(BlockReason::Metadata)
        );
        // AWS IMDSv2 IPv6: fd00:ec2::254 (inside ULA).
        let imds_v6 = "fd00:ec2::254".parse::<Ipv6Addr>().unwrap();
        assert_eq!(
            is_hard_blocked(IpAddr::V6(imds_v6)),
            Some(BlockReason::PrivateRange)
        );
    }

    #[test]
    fn hard_blocks_cover_private_ranges() {
        for ip in [
            Ipv4Addr::new(10, 0, 0, 1),
            Ipv4Addr::new(172, 16, 0, 1),
            Ipv4Addr::new(172, 31, 255, 254),
            Ipv4Addr::new(192, 168, 1, 1),
        ] {
            assert_eq!(
                is_hard_blocked(IpAddr::V4(ip)),
                Some(BlockReason::PrivateRange),
                "{ip}"
            );
        }
        // 172.32.x.x is NOT private.
        assert_eq!(
            is_hard_blocked(IpAddr::V4(Ipv4Addr::new(172, 32, 0, 1))),
            None
        );
    }

    #[test]
    fn hard_blocks_cover_cgnat_and_v6_link_local() {
        assert_eq!(
            is_hard_blocked(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1))),
            Some(BlockReason::CarrierGradeNat)
        );
        assert_eq!(
            is_hard_blocked(IpAddr::V4(Ipv4Addr::new(100, 127, 255, 254))),
            Some(BlockReason::CarrierGradeNat)
        );
        // 100.128.0.0 is NOT CGNAT.
        assert!(is_hard_blocked(IpAddr::V4(Ipv4Addr::new(100, 128, 0, 1))).is_none());
        let ll = "fe80::1".parse::<Ipv6Addr>().unwrap();
        assert_eq!(
            is_hard_blocked(IpAddr::V6(ll)),
            Some(BlockReason::LinkLocal)
        );
    }

    #[test]
    fn ipv4_mapped_v6_catches_mapped_loopback() {
        // ::ffff:127.0.0.1 should classify as v4 loopback, not pass.
        let mapped = "::ffff:127.0.0.1".parse::<Ipv6Addr>().unwrap();
        assert_eq!(
            is_hard_blocked(IpAddr::V6(mapped)),
            Some(BlockReason::HostLoopback)
        );
    }

    #[test]
    fn default_blocked_ports_include_smtp() {
        let p = GuestNetworkPolicy {
            allow_destinations: vec![AllowedDestination::Ipv4Cidr {
                addr: Ipv4Addr::new(0, 0, 0, 0),
                prefix: 0,
                ports: vec![],
            }],
            ..Default::default()
        };
        assert_eq!(
            p.classify(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), 25),
            Some(BlockReason::BlockedPort)
        );
        assert_eq!(
            p.classify(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), 465),
            Some(BlockReason::BlockedPort)
        );
        assert_eq!(
            p.classify(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), 587),
            Some(BlockReason::BlockedPort)
        );
        // 443 passes the port filter and the open allow-list.
        assert_eq!(p.classify(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), 443), None);
    }

    #[test]
    fn allow_list_entry_with_cidr_and_port_matches() {
        let p = GuestNetworkPolicy {
            allow_destinations: vec![AllowedDestination::Ipv4Cidr {
                addr: Ipv4Addr::new(203, 0, 113, 0),
                prefix: 24,
                ports: vec![443],
            }],
            ..Default::default()
        };
        // 203.0.113.0/24 is documentation range → hard-blocked
        // before the allow-list is consulted. Confirms the
        // hard-block-first ordering.
        assert_eq!(
            p.classify(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10)), 443),
            Some(BlockReason::Documentation)
        );
    }

    #[test]
    fn allow_list_hard_block_wins_over_misconfigured_allow() {
        // Operator typo: allowed loopback. The hard block-list wins.
        let p = GuestNetworkPolicy {
            allow_destinations: vec![AllowedDestination::Ipv4Cidr {
                addr: Ipv4Addr::new(0, 0, 0, 0),
                prefix: 0,
                ports: vec![],
            }],
            ..Default::default()
        };
        assert_eq!(
            p.classify(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 80),
            Some(BlockReason::HostLoopback)
        );
        assert_eq!(
            p.classify(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)), 80),
            Some(BlockReason::LinkLocal)
        );
    }

    #[test]
    fn cidr_matcher_handles_prefix_edges() {
        let net = Ipv4Addr::new(192, 0, 2, 0);
        assert!(ipv4_in_cidr(Ipv4Addr::new(192, 0, 2, 255), net, 24));
        assert!(!ipv4_in_cidr(Ipv4Addr::new(192, 0, 3, 0), net, 24));
        // Prefix 32 = exact match.
        assert!(ipv4_in_cidr(net, net, 32));
        assert!(!ipv4_in_cidr(Ipv4Addr::new(192, 0, 2, 1), net, 32));
        // Prefix 0 = match anything.
        assert!(ipv4_in_cidr(Ipv4Addr::new(8, 8, 8, 8), net, 0));
    }

    #[test]
    fn cidr_v6_matcher_handles_prefix_edges() {
        let net: Ipv6Addr = "2001:db8::".parse().unwrap();
        let inside: Ipv6Addr = "2001:db8::ffff".parse().unwrap();
        let outside: Ipv6Addr = "2001:db9::".parse().unwrap();
        assert!(ipv6_in_cidr(inside, net, 32));
        assert!(!ipv6_in_cidr(outside, net, 32));
        assert!(ipv6_in_cidr(outside, net, 0));
    }

    #[test]
    fn domain_name_entry_does_not_match_ip_by_itself() {
        // DomainName is matched by the resolver layer, not here.
        let d = AllowedDestination::DomainName {
            name: "example.com".into(),
            reresolve_secs: 60,
            ports: vec![443],
        };
        assert!(!d.matches_ip(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), 443));
    }

    #[test]
    fn counters_are_atomic_and_monotonic() {
        let c = NetworkUsageCounters::default();
        c.add_tx(100);
        c.add_tx(50);
        c.add_rx(200);
        c.record_connection_opened();
        c.record_connection_opened();
        c.record_blocked();
        assert_eq!(c.tx_bytes(), 150);
        assert_eq!(c.rx_bytes(), 200);
        assert_eq!(c.connections_opened(), 2);
        assert_eq!(c.blocked_by_policy(), 1);
    }

    #[test]
    fn documentation_and_reserved_ranges_are_blocked() {
        assert_eq!(
            is_hard_blocked(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1))),
            Some(BlockReason::Documentation)
        );
        assert_eq!(
            is_hard_blocked(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1))),
            Some(BlockReason::Documentation)
        );
        assert_eq!(
            is_hard_blocked(IpAddr::V4(Ipv4Addr::new(240, 0, 0, 1))),
            Some(BlockReason::Reserved)
        );
    }

    #[test]
    fn broadcast_and_multicast_are_blocked() {
        assert_eq!(
            is_hard_blocked(IpAddr::V4(Ipv4Addr::BROADCAST)),
            Some(BlockReason::MulticastOrBroadcast)
        );
        assert_eq!(
            is_hard_blocked(IpAddr::V4(Ipv4Addr::new(224, 0, 0, 1))),
            Some(BlockReason::MulticastOrBroadcast)
        );
        let v6mc: Ipv6Addr = "ff02::1".parse().unwrap();
        assert_eq!(
            is_hard_blocked(IpAddr::V6(v6mc)),
            Some(BlockReason::MulticastOrBroadcast)
        );
    }

    #[test]
    fn public_ipv4_passes_hard_block_list() {
        assert!(is_hard_blocked(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))).is_none());
        assert!(is_hard_blocked(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))).is_none());
        // 100.128.0.1 is outside CGNAT (100.64/10).
        assert!(is_hard_blocked(IpAddr::V4(Ipv4Addr::new(100, 128, 0, 1))).is_none());
    }

    #[test]
    fn permits_shorthand_matches_classify_none() {
        let p = GuestNetworkPolicy {
            allow_destinations: vec![AllowedDestination::Ipv4Cidr {
                addr: Ipv4Addr::new(1, 1, 1, 0),
                prefix: 24,
                ports: vec![443],
            }],
            ..Default::default()
        };
        assert!(p.permits(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), 443));
        assert!(!p.permits(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), 80));
        assert!(!p.permits(IpAddr::V4(Ipv4Addr::new(2, 2, 2, 2)), 443));
    }
}
