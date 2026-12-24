//! nftables ruleset generator keyed off [`GuestNetworkPolicy`].
//!
//! # Position in the stack
//!
//! This module is the host-side enforcement step for the planned
//! TAP/NAT datapath (`virtio-net` sub-PR #D). Each sandbox's TAP
//! interface (`nanovm-tap-<id>`) sits on an inet-table chain that
//! this generator fills with:
//!
//! 1. The hard block-list — always applied, regardless of operator
//!    allow-list, so a mis-configured allow-list cannot override
//!    loopback / metadata / RFC1918 denies.
//! 2. The port block-list — SMTP 25/465/587 by default, plus any
//!    operator overrides.
//! 3. The operator allow-list — CIDR and IP entries from
//!    [`AllowedDestination::Ipv4Cidr`] / [`AllowedDestination::Ipv6Cidr`].
//!    DNS-based entries are handled by [`crate::egress_gate`]
//!    pre-resolving to IPs at connect time; they are **not** emitted
//!    as nftables rules (no transparent DNS hijacking).
//! 4. Default-deny at the end of the forward chain.
//!
//! # What this module does *not* do
//!
//! - Does not shell out to `nft`. Generation is a pure function;
//!   the returned `String` is fed to `nft -f -` by the operator
//!   plumbing (future PR, needs root/CAP_NET_ADMIN).
//! - Does not install the ruleset. The TAP/NAT datapath owner
//!   (virtio-net sub-PR #D) invokes the generator per-sandbox at
//!   start-up and tears the chain down at shutdown.
//! - Does not implement the bandwidth/connection caps from
//!   [`GuestNetworkPolicy::bandwidth_bytes_per_sec`] /
//!   `max_connections`. Those are tc(8) / conntrack concerns,
//!   written in a separate module when the datapath lands.
//!
//! # Honest IPv6 statement
//!
//! The generator emits both `ip` and `ip6` saddr/daddr rules so a
//! dual-stack host does not have an "IPv4 blocked, IPv6 wide open"
//! regression. The default deny chain terminates both families.

use std::fmt::Write as _;

use crate::net_policy::{AllowedDestination, GuestNetworkPolicy};

/// Human-readable label for the per-sandbox table. The id is a
/// short opaque string (hex / UUID); the generator does not inspect
/// it beyond substitution into nft identifiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxTableName {
    /// Opaque identifier: `[A-Za-z0-9_]+`, up to 32 bytes.
    pub sandbox_id: String,
}

impl SandboxTableName {
    /// Build a name after validating the id. Returns `None` for an
    /// empty id or one that contains characters outside the nft
    /// identifier alphabet. The caller — usually the TAP/NAT
    /// datapath picking an id from a UUID or the VM's `VmId` hex —
    /// is responsible for the uniqueness of `sandbox_id` across
    /// concurrent sandboxes.
    pub fn new(sandbox_id: impl Into<String>) -> Option<Self> {
        let s = sandbox_id.into();
        if s.is_empty() || s.len() > 32 {
            return None;
        }
        if !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return None;
        }
        Some(Self { sandbox_id: s })
    }

    /// Name of the nft table that holds the sandbox's chains.
    pub fn table(&self) -> String {
        format!("nanovm_{}", self.sandbox_id)
    }
}

/// Error returned by [`generate_ruleset`] when its inputs cannot be
/// safely embedded in the generated nft text (e.g. an attacker-
/// controlled interface name trying to inject nft syntax).
#[derive(Debug, PartialEq, Eq)]
pub enum RulesetError {
    /// The interface name violates the Linux `IFNAMSIZ`/alphabet
    /// rules (`[A-Za-z0-9_-]{1,15}`), or is otherwise unsafe to
    /// embed in `iifname "…"`.
    InvalidInterfaceName(String),
}

impl std::fmt::Display for RulesetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidInterfaceName(name) => {
                write!(f, "invalid interface name for nft ruleset: {name:?}")
            }
        }
    }
}

impl std::error::Error for RulesetError {}

/// Linux interface names are at most 15 bytes (IFNAMSIZ=16 including
/// trailing NUL) and must not contain `/`, whitespace, control chars
/// or quotes — so nft's `iifname "…"` form cannot be escaped out of
/// by a hostile value.
fn validate_iface(name: &str) -> Result<(), RulesetError> {
    if name.is_empty() || name.len() > 15 {
        return Err(RulesetError::InvalidInterfaceName(name.to_owned()));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(RulesetError::InvalidInterfaceName(name.to_owned()));
    }
    Ok(())
}

/// Generate a complete nftables ruleset for one sandbox.
///
/// `iface` is the host-side TAP interface the sandbox's guest
/// virtio-net device is bridged to (e.g. `nanovm-tap-01`). The
/// forward chain filters packets whose *input* interface matches
/// `iface` — i.e. packets originated by the guest. The name is
/// validated against the Linux `IFNAMSIZ` and the nft identifier
/// alphabet so a caller-supplied value cannot inject nft syntax.
///
/// The output is one nft `add table` / `add chain` / `add rule`
/// statement per line, suitable for `nft -f -`. Running it a second
/// time against the same table will append duplicate rules; use
/// [`destroy_ruleset`] to tear down before regenerating.
///
/// # Errors
///
/// Returns [`RulesetError::InvalidInterfaceName`] when `iface` is
/// outside `[A-Za-z0-9_-]{1,15}`.
pub fn generate_ruleset(
    policy: &GuestNetworkPolicy,
    table: &SandboxTableName,
    iface: &str,
) -> Result<String, RulesetError> {
    validate_iface(iface)?;
    let mut out = String::with_capacity(2048);
    let t = table.table();
    writeln!(out, "# Generated by vm-core::nftables_ruleset.").unwrap();
    writeln!(
        out,
        "# Default-deny egress for sandbox interface {iface}. Do not edit by hand."
    )
    .unwrap();
    writeln!(out, "add table inet {t}").unwrap();
    // Chain policy stays `accept` so packets from *other* interfaces
    // (Docker, k8s CNI, operator's own VMs) pass through our base
    // chain untouched. Our sandbox's policy is enforced by the
    // explicit `accept`/`drop` rules below that are all gated on
    // `iifname "<iface>"`, plus a terminal `iifname "<iface>" drop`
    // at the very end of this function — so default-deny still
    // applies to *our* sandbox while unrelated host forwarding is
    // not broken.
    writeln!(
        out,
        "add chain inet {t} forward_egress \
         {{ type filter hook forward priority 0 ; policy accept ; }}"
    )
    .unwrap();
    // Short-circuit for non-sandbox traffic: any packet whose input
    // interface is not our sandbox's TAP leaves this chain without
    // further inspection. Keeps the per-sandbox rule count the only
    // cost for the rest of the host.
    writeln!(
        out,
        "add rule inet {t} forward_egress iifname != \"{iface}\" return"
    )
    .unwrap();

    // --- Hard block-list: always applied, before allow-list ---
    for cidr in hard_block_v4() {
        writeln!(
            out,
            "add rule inet {t} forward_egress iifname \"{iface}\" ip daddr {cidr} \
             counter drop comment \"hard-block v4\""
        )
        .unwrap();
    }
    for cidr in hard_block_v6() {
        writeln!(
            out,
            "add rule inet {t} forward_egress iifname \"{iface}\" ip6 daddr {cidr} \
             counter drop comment \"hard-block v6\""
        )
        .unwrap();
    }

    // --- Port block-list: SMTP family by default ---
    for port in &policy.blocked_ports {
        writeln!(
            out,
            "add rule inet {t} forward_egress iifname \"{iface}\" \
             tcp dport {port} counter drop comment \"blocked-port\""
        )
        .unwrap();
    }

    // --- Concurrent-connection count cap ---
    // `ct count over N` matches when the conntrack table already
    // holds N entries that match the rule's context (the chain is
    // per-sandbox, so the count is per-sandbox). Available since
    // nftables 0.9.6. Dropping NEW connections above the cap bounds
    // the conntrack-table footprint of one sandbox without
    // affecting established flows.
    if let Some(cap) = policy.max_connections {
        writeln!(
            out,
            "add rule inet {t} forward_egress iifname \"{iface}\" \
             ct state new ct count over {cap} counter drop \
             comment \"max-conns\""
        )
        .unwrap();
    }

    // --- New-connection rate cap ---
    // Drops NEW outbound TCP connections above the configured rate,
    // regardless of allow-list. Protects the host NAT state table
    // and operator conntrack from a burst of fan-out from one
    // sandbox. Placed before the allow-list so an allow-listed
    // destination also obeys the cap.
    if let Some(rate) = policy.new_tcp_conns_per_sec {
        writeln!(
            out,
            "add rule inet {t} forward_egress iifname \"{iface}\" \
             ct state new limit rate over {rate}/second counter drop \
             comment \"new-conn-rate\""
        )
        .unwrap();
    }

    // --- Allow-list: CIDR/IP entries only (DNS pre-resolved by egress_gate) ---
    for entry in &policy.allow_destinations {
        match entry {
            AllowedDestination::Ipv4Cidr {
                addr,
                prefix,
                ports,
            } => emit_cidr_accept(
                &mut out,
                &t,
                iface,
                "ip",
                &format!("{addr}/{prefix}"),
                ports,
            ),
            AllowedDestination::Ipv6Cidr {
                addr,
                prefix,
                ports,
            } => emit_cidr_accept(
                &mut out,
                &t,
                iface,
                "ip6",
                &format!("{addr}/{prefix}"),
                ports,
            ),
            AllowedDestination::DomainName { .. } => {
                // Resolved at connect-time by egress_gate. The gate
                // calls check_destination(ip, port) after resolution,
                // which consults policy classify(); the IP, if public
                // and on an Ipv4/Ipv6Cidr allow entry, passes nftables.
                // We do not emit rules for DomainName entries.
            }
        }
    }

    // Terminal default-drop for *our* sandbox: everything that
    // reached here on our iifname did not match an allow rule, so
    // deny it. The chain's policy is `accept` so the drop must be
    // explicit, pinned to our iifname so non-sandbox traffic (which
    // was already short-circuited by the first rule's `return`)
    // never reaches this line anyway.
    writeln!(
        out,
        "add rule inet {t} forward_egress iifname \"{iface}\" \
         counter drop comment \"default-deny\""
    )
    .unwrap();
    Ok(out)
}

fn emit_cidr_accept(
    out: &mut String,
    t: &str,
    iface: &str,
    family: &str,
    cidr: &str,
    ports: &[u16],
) {
    if ports.is_empty() {
        // Empty port list = any TCP port. UDP/ICMP/SCTP are not
        // emitted; a tenant that wants UDP must grow a separate
        // policy axis (see `docs/network-policy.md` on scope).
        // Keeping the accept rule TCP-only mirrors the port
        // block-list's TCP-only scope so the two axes don't
        // disagree on protocol.
        writeln!(
            out,
            "add rule inet {t} forward_egress iifname \"{iface}\" \
             {family} daddr {cidr} meta l4proto tcp counter accept \
             comment \"allow-list\""
        )
        .unwrap();
        return;
    }
    let ports_set = ports
        .iter()
        .map(|p| p.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    writeln!(
        out,
        "add rule inet {t} forward_egress iifname \"{iface}\" \
         {family} daddr {cidr} tcp dport {{ {ports_set} }} counter accept comment \"allow-list\""
    )
    .unwrap();
}

/// IPv4 hard-block prefixes. Mirrors
/// [`crate::net_policy::is_hard_blocked`].
fn hard_block_v4() -> &'static [&'static str] {
    &[
        "0.0.0.0/8",          // unspecified
        "127.0.0.0/8",        // loopback
        "169.254.0.0/16",     // link-local (incl. cloud metadata 169.254.169.254)
        "100.100.100.200/32", // Alibaba metadata
        "100.64.0.0/10",      // CGNAT
        "10.0.0.0/8",         // RFC1918
        "172.16.0.0/12",      // RFC1918
        "192.168.0.0/16",     // RFC1918
        "224.0.0.0/4",        // multicast
        "255.255.255.255/32", // broadcast
        "192.0.2.0/24",       // doc
        "198.51.100.0/24",    // doc
        "203.0.113.0/24",     // doc
        "240.0.0.0/4",        // reserved class E
    ]
}

fn hard_block_v6() -> &'static [&'static str] {
    &[
        "::/128",        // unspecified
        "::1/128",       // loopback
        "fe80::/10",     // link-local
        "fc00::/7",      // ULA (incl. fd00:ec2::254 AWS IMDSv2)
        "ff00::/8",      // multicast
        "2001:db8::/32", // doc
        "::ffff:0:0/96", // IPv4-mapped (defence in depth: v4 rules handle it too)
    ]
}

/// Generate the inverse of [`generate_ruleset`]: tears the sandbox
/// table down. Call at sandbox shutdown.
///
/// Uses `destroy table` (nft ≥ 1.0.3) rather than `delete table` so
/// a double-teardown or a sweep against a table that is already
/// gone is a no-op instead of an error — important for the
/// orphan-reap path (`host_netsetup::reap_orphans_from_lists`)
/// which may race against a successful Drop teardown.
pub fn destroy_ruleset(table: &SandboxTableName) -> String {
    format!("destroy table inet {}\n", table.table())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn tn() -> SandboxTableName {
        SandboxTableName::new("abc123").unwrap()
    }

    #[test]
    fn table_name_validates_alphabet() {
        assert!(SandboxTableName::new("abc").is_some());
        assert!(SandboxTableName::new("ABC_123").is_some());
        assert!(SandboxTableName::new("").is_none());
        assert!(SandboxTableName::new("a b").is_none());
        assert!(SandboxTableName::new("a;drop").is_none());
        assert!(SandboxTableName::new("a-b").is_none());
        assert!(SandboxTableName::new("x".repeat(33)).is_none());
    }

    #[test]
    fn default_policy_emits_hard_blocks_ports_and_default_drop_policy() {
        let p = GuestNetworkPolicy::default();
        let rs = generate_ruleset(&p, &tn(), "nanovm-tap-01").unwrap();
        assert!(rs.contains("add table inet nanovm_abc123"));
        // Chain policy stays `accept` so non-sandbox forwarding is
        // not broken; the first rule returns for non-sandbox
        // traffic, and a terminal drop pinned to our iifname
        // provides the per-sandbox default-deny.
        assert!(rs.contains("policy accept"));
        assert!(rs.contains("iifname != \"nanovm-tap-01\" return"));
        assert!(rs.contains("iifname \"nanovm-tap-01\" counter drop comment \"default-deny\""));
        // Hard-block samples, both families.
        assert!(rs.contains("ip daddr 127.0.0.0/8 counter drop"));
        assert!(rs.contains("ip daddr 169.254.0.0/16 counter drop"));
        assert!(rs.contains("ip daddr 100.100.100.200/32 counter drop"));
        assert!(rs.contains("ip daddr 10.0.0.0/8 counter drop"));
        assert!(rs.contains("ip6 daddr ::1/128 counter drop"));
        assert!(rs.contains("ip6 daddr fc00::/7 counter drop"));
        // Default-blocked ports.
        assert!(rs.contains("tcp dport 25 counter drop"));
        assert!(rs.contains("tcp dport 465 counter drop"));
        assert!(rs.contains("tcp dport 587 counter drop"));
        // No accept rules in the default policy (empty allow-list).
        assert!(!rs.contains("counter accept"));
    }

    #[test]
    fn non_sandbox_traffic_short_circuits_before_any_drop() {
        // Guarantees the host's other forwarding is not broken: the
        // first rule must be `iifname != "<iface>" return`, before
        // any hard-block drop, so unrelated packets never see a
        // deny verdict from our chain.
        let p = GuestNetworkPolicy::default();
        let rs = generate_ruleset(&p, &tn(), "nanovm-tap-01").unwrap();
        let shortcut = rs.find("iifname != \"nanovm-tap-01\" return").unwrap();
        let first_drop = rs.find("counter drop").unwrap();
        assert!(
            shortcut < first_drop,
            "non-sandbox short-circuit must precede every drop rule"
        );
    }

    #[test]
    fn allow_list_cidr_emits_accept_with_port_set() {
        let p = GuestNetworkPolicy {
            allow_destinations: vec![AllowedDestination::Ipv4Cidr {
                addr: Ipv4Addr::new(93, 184, 216, 0),
                prefix: 24,
                ports: vec![443, 8443],
            }],
            ..Default::default()
        };
        let rs = generate_ruleset(&p, &tn(), "nanovm-tap-01").unwrap();
        assert!(rs.contains("ip daddr 93.184.216.0/24 tcp dport { 443, 8443 } counter accept"));
    }

    #[test]
    fn allow_list_cidr_empty_ports_means_any_tcp() {
        let p = GuestNetworkPolicy {
            allow_destinations: vec![AllowedDestination::Ipv4Cidr {
                addr: Ipv4Addr::new(93, 184, 216, 0),
                prefix: 24,
                ports: vec![],
            }],
            ..Default::default()
        };
        let rs = generate_ruleset(&p, &tn(), "nanovm-tap-01").unwrap();
        // TCP-only: `meta l4proto tcp` scopes the accept so UDP/
        // ICMP/SCTP are not implicitly allowed, matching the port
        // block-list's TCP-only scope.
        assert!(rs.contains("ip daddr 93.184.216.0/24 meta l4proto tcp counter accept"));
        assert!(!rs.contains("93.184.216.0/24 tcp dport"));
    }

    #[test]
    fn domain_name_entries_emit_no_rules() {
        let p = GuestNetworkPolicy {
            allow_destinations: vec![AllowedDestination::DomainName {
                name: "api.example.com".into(),
                reresolve_secs: 60,
                ports: vec![443],
            }],
            ..Default::default()
        };
        let rs = generate_ruleset(&p, &tn(), "nanovm-tap-01").unwrap();
        // Resolved at connect time, not transparent DNS hijacking.
        assert!(!rs.contains("api.example.com"));
        // Hard-blocks still present.
        assert!(rs.contains("127.0.0.0/8"));
    }

    #[test]
    fn hard_block_precedes_allow_list_textually() {
        // Rule order matters inside nft chains; hard-block rules
        // must appear before the allow-list accepts, so a packet
        // to 127.0.0.1 hits drop before any wildcard accept.
        let p = GuestNetworkPolicy {
            allow_destinations: vec![AllowedDestination::Ipv4Cidr {
                addr: Ipv4Addr::new(0, 0, 0, 0),
                prefix: 0,
                ports: vec![],
            }],
            ..Default::default()
        };
        let rs = generate_ruleset(&p, &tn(), "nanovm-tap-01").unwrap();
        let drop_127 = rs.find("127.0.0.0/8 counter drop").unwrap();
        let accept_universal = rs
            .find("0.0.0.0/0 meta l4proto tcp counter accept")
            .unwrap();
        assert!(
            drop_127 < accept_universal,
            "hard-block drop must come before universal accept"
        );
    }

    #[test]
    fn destroy_is_idempotent_single_command() {
        let out = destroy_ruleset(&tn());
        // `destroy table` is idempotent on nft ≥ 1.0.3 — a repeat
        // or a sweep against an already-removed table is a no-op
        // rather than an error.
        assert_eq!(out, "destroy table inet nanovm_abc123\n");
    }

    #[test]
    fn interface_name_is_embedded_literally() {
        let p = GuestNetworkPolicy::default();
        let rs = generate_ruleset(&p, &tn(), "nanovm-tap-07").unwrap();
        assert!(rs.contains("iifname \"nanovm-tap-07\""));
    }

    #[test]
    fn iface_name_rejects_injection_and_oversize() {
        let p = GuestNetworkPolicy::default();
        // Quote attempt — would break out of iifname "…" if accepted.
        assert_eq!(
            generate_ruleset(&p, &tn(), "a\"b").unwrap_err(),
            RulesetError::InvalidInterfaceName("a\"b".into())
        );
        // Whitespace.
        assert_eq!(
            generate_ruleset(&p, &tn(), "ab c").unwrap_err(),
            RulesetError::InvalidInterfaceName("ab c".into())
        );
        // Semicolon attempt.
        assert_eq!(
            generate_ruleset(&p, &tn(), "x;y").unwrap_err(),
            RulesetError::InvalidInterfaceName("x;y".into())
        );
        // 16 bytes — one past Linux IFNAMSIZ-1.
        assert_eq!(
            generate_ruleset(&p, &tn(), &"a".repeat(16)).unwrap_err(),
            RulesetError::InvalidInterfaceName("a".repeat(16))
        );
        // Empty.
        assert!(generate_ruleset(&p, &tn(), "").is_err());
        // Ok shapes.
        assert!(generate_ruleset(&p, &tn(), "nanovm-tap-01").is_ok());
        assert!(generate_ruleset(&p, &tn(), "eth0").is_ok());
        assert!(generate_ruleset(&p, &tn(), "a_b-c").is_ok());
    }

    #[test]
    fn max_connections_emits_ct_count_rule_before_allow_list() {
        let p = GuestNetworkPolicy {
            allow_destinations: vec![AllowedDestination::Ipv4Cidr {
                addr: Ipv4Addr::new(93, 184, 216, 0),
                prefix: 24,
                ports: vec![443],
            }],
            max_connections: Some(128),
            ..Default::default()
        };
        let rs = generate_ruleset(&p, &tn(), "nanovm-tap-01").unwrap();
        let cap_idx = rs.find("max-conns").expect("ct count rule emitted");
        let allow_idx = rs.find("allow-list").expect("allow-list emitted");
        assert!(
            cap_idx < allow_idx,
            "ct count rule must precede allow-list so an allow-listed dest also obeys the cap"
        );
        assert!(rs.contains("ct state new ct count over 128"));
    }

    #[test]
    fn no_ct_count_rule_when_max_connections_unset() {
        let p = GuestNetworkPolicy::default();
        let rs = generate_ruleset(&p, &tn(), "nanovm-tap-01").unwrap();
        assert!(!rs.contains("max-conns"));
        assert!(!rs.contains("ct count over"));
    }

    #[test]
    fn new_tcp_conns_per_sec_emits_rate_rule_before_allow_list() {
        let p = GuestNetworkPolicy {
            allow_destinations: vec![AllowedDestination::Ipv4Cidr {
                addr: Ipv4Addr::new(93, 184, 216, 0),
                prefix: 24,
                ports: vec![443],
            }],
            new_tcp_conns_per_sec: Some(20),
            ..Default::default()
        };
        let rs = generate_ruleset(&p, &tn(), "nanovm-tap-01").unwrap();
        let rate_idx = rs.find("new-conn-rate").expect("rate rule emitted");
        let allow_idx = rs.find("allow-list").expect("allow-list emitted");
        assert!(
            rate_idx < allow_idx,
            "rate rule must precede allow-list so an allow-listed dest still obeys the cap"
        );
        assert!(rs.contains("ct state new limit rate over 20/second"));
    }

    #[test]
    fn no_rate_rule_when_new_conns_cap_unset() {
        let p = GuestNetworkPolicy::default();
        let rs = generate_ruleset(&p, &tn(), "nanovm-tap-01").unwrap();
        assert!(!rs.contains("new-conn-rate"));
        assert!(!rs.contains("limit rate over"));
    }

    #[test]
    fn ipv6_allow_list_emits_ip6_family() {
        use std::net::Ipv6Addr;
        let p = GuestNetworkPolicy {
            allow_destinations: vec![AllowedDestination::Ipv6Cidr {
                addr: "2001:4860:4860::".parse::<Ipv6Addr>().unwrap(),
                prefix: 48,
                ports: vec![443],
            }],
            ..Default::default()
        };
        let rs = generate_ruleset(&p, &tn(), "nanovm-tap-01").unwrap();
        assert!(rs.contains("ip6 daddr 2001:4860:4860::/48 tcp dport { 443 } counter accept"));
    }
}
