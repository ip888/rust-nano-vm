//! Egress gate — the single permit-or-deny checkpoint every real
//! host-side egress path consults before a guest-originated flow is
//! allowed to reach the kernel.
//!
//! # Position in the stack
//!
//! - [`crate::net_policy::GuestNetworkPolicy`] holds the rules.
//! - [`EgressGate`] holds the *runtime* side: a cached DNS
//!   resolver for [`crate::net_policy::AllowedDestination::DomainName`]
//!   entries, a reference to the policy, and a reference to the
//!   per-sandbox [`crate::net_policy::NetworkUsageCounters`] so each
//!   check increments the counter the control plane bills from.
//! - The future TAP/NAT datapath (`virtio-net` sub-PR #D) and any
//!   host-side outbound proxy call [`EgressGate::check_destination`]
//!   on every new connection; a `None` return permits the connect,
//!   a `Some(BlockReason)` return refuses it.
//!
//! # Why DNS resolution lives here, not in the policy
//!
//! A [`GuestNetworkPolicy`] is a pure value: cheap to clone, cheap
//! to serialise, no side effects. DNS resolution has side effects
//! (network I/O, time) and state (caches, expiries). Mixing them
//! would make the policy type a resource to open and close rather
//! than a data value. Keeping them split lets the policy ride on
//! every snapshot and VM-handle without dragging the resolver with
//! it.
//!
//! # Rebind-safe path
//!
//! For every [`AllowedDestination::DomainName`] entry, the gate:
//!
//! 1. Re-resolves the host name on the host side (never asks the
//!    guest's resolver) when the cached entry is older than
//!    `reresolve_secs`.
//! 2. **Re-checks every resolved IP against
//!    [`crate::net_policy::is_hard_blocked`]** so an attacker-owned
//!    domain that rebinds to `127.0.0.1`, `169.254.169.254` or an
//!    RFC 1918 address fails the final gate even though the host
//!    name was allow-listed.
//! 3. Records the resolved IPs in the cache, so the pool of
//!    per-destination addresses for the next TCP connect is the one
//!    the gate just approved. A connect that bypasses this step
//!    would still be caught by the hard block-list check in
//!    [`EgressGate::check_destination`].
//!
//! The honest limits of this scheme are in `docs/network-policy.md`:
//! DNS rebinding is fully defeated only by CIDR-only allow-lists
//! or a kernel-side `socket_connect` hook (BPF LSM).

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::net_policy::{
    is_hard_blocked, AllowedDestination, BlockReason, GuestNetworkPolicy, NetworkUsageCounters,
};

/// Resolve a host name to a list of IPs on the host side.
///
/// Trait so tests can inject a deterministic resolver without
/// touching real DNS, and so a future implementation can swap in
/// `hickory-resolver` or a VPC-only resolver without changing
/// callers.
pub trait HostResolver: Send + Sync + std::fmt::Debug {
    /// Resolve `host` to zero or more IPs. An empty return is
    /// treated as "no answer"; the gate denies in that case.
    ///
    /// # Errors
    ///
    /// Any resolver failure is returned as a short string; the gate
    /// turns it into [`BlockReason::NotOnAllowList`] so an outage in
    /// the resolver fails closed, not open.
    fn resolve(&self, host: &str) -> Result<Vec<IpAddr>, String>;
}

/// Standard-library blocking resolver.
///
/// Uses `(host, 0).to_socket_addrs()` from `std::net`. Blocking —
/// callers from an async context should wrap in `spawn_blocking`.
/// Returns an empty list when the host resolves to zero addresses.
#[derive(Debug, Default)]
pub struct StdResolver;

impl HostResolver for StdResolver {
    fn resolve(&self, host: &str) -> Result<Vec<IpAddr>, String> {
        use std::net::ToSocketAddrs;
        let iter = (host, 0u16)
            .to_socket_addrs()
            .map_err(|e| format!("{host}: {e}"))?;
        Ok(iter.map(|sa| sa.ip()).collect())
    }
}

#[derive(Debug, Clone)]
struct CacheEntry {
    ips: Vec<IpAddr>,
    resolved_at: Instant,
    ttl: Duration,
}

/// Runtime gate consulted on every guest-originated connect.
///
/// Cheap to clone (all state lives behind an `Arc`). One gate per
/// sandbox; share across threads freely.
#[derive(Debug, Clone)]
pub struct EgressGate {
    policy: Arc<GuestNetworkPolicy>,
    counters: Arc<NetworkUsageCounters>,
    resolver: Arc<dyn HostResolver>,
    cache: Arc<Mutex<HashMap<String, CacheEntry>>>,
}

impl EgressGate {
    /// Build a gate over `policy` using `resolver` for DNS. Counters
    /// are allocated fresh.
    pub fn new(policy: Arc<GuestNetworkPolicy>, resolver: Arc<dyn HostResolver>) -> Self {
        Self::with_counters(policy, resolver, Arc::new(NetworkUsageCounters::default()))
    }

    /// Build a gate over `policy` using `resolver` for DNS and
    /// `counters` shared with the control-plane billing reader.
    pub fn with_counters(
        policy: Arc<GuestNetworkPolicy>,
        resolver: Arc<dyn HostResolver>,
        counters: Arc<NetworkUsageCounters>,
    ) -> Self {
        Self {
            policy,
            counters,
            resolver,
            cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Read-only access to the counters the gate updates. The
    /// control plane's billing read path holds the same `Arc`.
    pub fn counters(&self) -> &Arc<NetworkUsageCounters> {
        &self.counters
    }

    /// Permit-or-deny check for a connect to a raw IP and port.
    ///
    /// Returns `None` when the destination is permitted;
    /// `Some(reason)` otherwise. Side effect: the matching usage
    /// counter is incremented.
    pub fn check_destination(&self, ip: IpAddr, port: u16) -> Option<BlockReason> {
        match self.policy.classify(ip, port) {
            None => {
                self.counters.record_connection_opened();
                None
            }
            Some(reason) => {
                self.counters.record_blocked();
                Some(reason)
            }
        }
    }

    /// Permit-or-deny check for a connect by host name.
    ///
    /// 1. If `host` parses as an IP, dispatch to
    ///    [`Self::check_destination`].
    /// 2. Otherwise resolve `host` on the host side (consulting the
    ///    cache), re-check every resolved IP against
    ///    [`is_hard_blocked`], then verify the host name matches a
    ///    [`AllowedDestination::DomainName`] entry with the given
    ///    port.
    /// 3. On success, return a resolved IP the caller should
    ///    connect to (the first one that passes). On failure,
    ///    return a [`BlockReason`].
    ///
    /// Side effect: usage counters are updated on both branches.
    pub fn check_host(&self, host: &str, port: u16) -> Result<IpAddr, BlockReason> {
        if let Ok(ip) = host.parse::<IpAddr>() {
            return match self.check_destination(ip, port) {
                None => Ok(ip),
                Some(r) => Err(r),
            };
        }
        if !self.policy.allow_destinations.iter().any(|d| {
            matches!(
                d,
                AllowedDestination::DomainName { name, ports, .. }
                    if name.eq_ignore_ascii_case(host)
                        && (ports.is_empty() || ports.contains(&port))
            )
        }) {
            self.counters.record_blocked();
            return Err(BlockReason::NotOnAllowList);
        }
        if self.policy.blocked_ports.contains(&port) {
            self.counters.record_blocked();
            return Err(BlockReason::BlockedPort);
        }
        let ttl = self
            .policy
            .allow_destinations
            .iter()
            .find_map(|d| match d {
                AllowedDestination::DomainName {
                    name,
                    reresolve_secs,
                    ..
                } if name.eq_ignore_ascii_case(host) => Some(Duration::from_secs(*reresolve_secs)),
                _ => None,
            })
            .unwrap_or(Duration::from_secs(0));
        let ips = match self.resolve_cached(host, ttl) {
            Ok(v) if !v.is_empty() => v,
            _ => {
                self.counters.record_blocked();
                return Err(BlockReason::NotOnAllowList);
            }
        };
        for ip in ips {
            if is_hard_blocked(ip).is_some() {
                continue;
            }
            self.counters.record_connection_opened();
            return Ok(ip);
        }
        self.counters.record_blocked();
        Err(BlockReason::NotOnAllowList)
    }

    fn resolve_cached(&self, host: &str, ttl: Duration) -> Result<Vec<IpAddr>, String> {
        {
            let cache = self.cache.lock().unwrap();
            if let Some(entry) = cache.get(host) {
                if entry.resolved_at.elapsed() < entry.ttl {
                    return Ok(entry.ips.clone());
                }
            }
        }
        let ips = self.resolver.resolve(host)?;
        let mut cache = self.cache.lock().unwrap();
        cache.insert(
            host.to_string(),
            CacheEntry {
                ips: ips.clone(),
                resolved_at: Instant::now(),
                ttl,
            },
        );
        Ok(ips)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net_policy::{AllowedDestination, GuestNetworkPolicy};
    use std::net::Ipv4Addr;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[derive(Debug, Default)]
    struct FakeResolver {
        map: Mutex<HashMap<String, Vec<IpAddr>>>,
        calls: AtomicU32,
    }
    impl FakeResolver {
        fn with(entries: &[(&str, &[&str])]) -> Self {
            let mut m = HashMap::new();
            for (host, ips) in entries {
                m.insert(
                    (*host).to_string(),
                    ips.iter().map(|s| s.parse().unwrap()).collect(),
                );
            }
            Self {
                map: Mutex::new(m),
                calls: AtomicU32::new(0),
            }
        }
    }
    impl HostResolver for FakeResolver {
        fn resolve(&self, host: &str) -> Result<Vec<IpAddr>, String> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            Ok(self
                .map
                .lock()
                .unwrap()
                .get(host)
                .cloned()
                .unwrap_or_default())
        }
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn policy_allowing_v4(cidr_addr: Ipv4Addr, prefix: u8, ports: Vec<u16>) -> GuestNetworkPolicy {
        GuestNetworkPolicy {
            allow_destinations: vec![AllowedDestination::Ipv4Cidr {
                addr: cidr_addr,
                prefix,
                ports,
            }],
            ..Default::default()
        }
    }

    #[test]
    fn check_destination_permits_allow_listed_cidr() {
        let p = policy_allowing_v4(Ipv4Addr::new(1, 1, 1, 0), 24, vec![443]);
        let g = EgressGate::new(Arc::new(p), Arc::new(FakeResolver::default()));
        assert_eq!(g.check_destination(ip("1.1.1.5"), 443), None);
        assert_eq!(g.counters.connections_opened(), 1);
        assert_eq!(g.counters.blocked_by_policy(), 0);
    }

    #[test]
    fn check_destination_denies_off_allow_list() {
        let p = policy_allowing_v4(Ipv4Addr::new(1, 1, 1, 0), 24, vec![443]);
        let g = EgressGate::new(Arc::new(p), Arc::new(FakeResolver::default()));
        assert_eq!(
            g.check_destination(ip("8.8.8.8"), 443),
            Some(BlockReason::NotOnAllowList)
        );
        assert_eq!(g.counters.blocked_by_policy(), 1);
    }

    #[test]
    fn check_destination_denies_hard_block_even_if_allow_is_universal() {
        let p = policy_allowing_v4(Ipv4Addr::new(0, 0, 0, 0), 0, vec![]);
        let g = EgressGate::new(Arc::new(p), Arc::new(FakeResolver::default()));
        assert_eq!(
            g.check_destination(ip("169.254.169.254"), 80),
            Some(BlockReason::LinkLocal)
        );
        assert_eq!(g.counters.blocked_by_policy(), 1);
    }

    #[test]
    fn check_host_rejects_name_not_on_allow_list() {
        let p = policy_allowing_v4(Ipv4Addr::new(1, 1, 1, 0), 24, vec![443]);
        let r = FakeResolver::with(&[("api.example.com", &["1.1.1.1"])]);
        let g = EgressGate::new(Arc::new(p), Arc::new(r));
        assert_eq!(
            g.check_host("api.example.com", 443),
            Err(BlockReason::NotOnAllowList)
        );
    }

    #[test]
    fn check_host_resolves_and_returns_ip_for_allow_listed_name() {
        let p = GuestNetworkPolicy {
            allow_destinations: vec![AllowedDestination::DomainName {
                name: "api.example.com".into(),
                reresolve_secs: 30,
                ports: vec![443],
            }],
            ..Default::default()
        };
        let r = FakeResolver::with(&[("api.example.com", &["93.184.216.34"])]);
        let g = EgressGate::new(Arc::new(p), Arc::new(r));
        let ip = g.check_host("api.example.com", 443).unwrap();
        assert_eq!(ip, "93.184.216.34".parse::<IpAddr>().unwrap());
        assert_eq!(g.counters.connections_opened(), 1);
    }

    #[test]
    fn check_host_rebind_to_loopback_is_denied_even_if_name_allowed() {
        let p = GuestNetworkPolicy {
            allow_destinations: vec![AllowedDestination::DomainName {
                name: "attacker.example".into(),
                reresolve_secs: 0,
                ports: vec![80],
            }],
            ..Default::default()
        };
        // The attacker's DNS returns 127.0.0.1 — the hard-block gate
        // catches it even though the name is allow-listed.
        let r = FakeResolver::with(&[("attacker.example", &["127.0.0.1"])]);
        let g = EgressGate::new(Arc::new(p), Arc::new(r));
        assert_eq!(
            g.check_host("attacker.example", 80),
            Err(BlockReason::NotOnAllowList)
        );
        assert_eq!(g.counters.blocked_by_policy(), 1);
    }

    #[test]
    fn check_host_rebind_to_metadata_is_denied() {
        let p = GuestNetworkPolicy {
            allow_destinations: vec![AllowedDestination::DomainName {
                name: "attacker.example".into(),
                reresolve_secs: 0,
                ports: vec![80],
            }],
            ..Default::default()
        };
        let r = FakeResolver::with(&[("attacker.example", &["169.254.169.254"])]);
        let g = EgressGate::new(Arc::new(p), Arc::new(r));
        assert!(g.check_host("attacker.example", 80).is_err());
    }

    #[test]
    fn check_host_picks_first_public_ip_when_resolver_returns_mixed() {
        let p = GuestNetworkPolicy {
            allow_destinations: vec![AllowedDestination::DomainName {
                name: "mixed.example".into(),
                reresolve_secs: 0,
                ports: vec![443],
            }],
            ..Default::default()
        };
        // First IP is private (would be blocked), second is public.
        let r = FakeResolver::with(&[("mixed.example", &["10.0.0.1", "93.184.216.34"])]);
        let g = EgressGate::new(Arc::new(p), Arc::new(r));
        let got = g.check_host("mixed.example", 443).unwrap();
        assert_eq!(got, "93.184.216.34".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn check_host_literal_ip_bypasses_resolver() {
        let p = policy_allowing_v4(Ipv4Addr::new(1, 1, 1, 0), 24, vec![443]);
        let r = Arc::new(FakeResolver::default());
        let g = EgressGate::new(Arc::new(p), r.clone());
        assert_eq!(g.check_host("1.1.1.5", 443).unwrap(), ip("1.1.1.5"));
        assert_eq!(r.calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn check_host_blocked_port_denied_before_resolve() {
        let p = GuestNetworkPolicy {
            allow_destinations: vec![AllowedDestination::DomainName {
                name: "mail.example".into(),
                reresolve_secs: 30,
                ports: vec![25],
            }],
            ..Default::default()
        };
        let r = Arc::new(FakeResolver::with(&[("mail.example", &["93.184.216.34"])]));
        let g = EgressGate::new(Arc::new(p), r.clone());
        assert_eq!(
            g.check_host("mail.example", 25),
            Err(BlockReason::BlockedPort)
        );
        // Resolver was not called — port check short-circuited.
        assert_eq!(r.calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn resolver_cache_short_circuits_within_ttl() {
        let p = GuestNetworkPolicy {
            allow_destinations: vec![AllowedDestination::DomainName {
                name: "cached.example".into(),
                reresolve_secs: 60,
                ports: vec![443],
            }],
            ..Default::default()
        };
        let r = Arc::new(FakeResolver::with(&[(
            "cached.example",
            &["93.184.216.34"],
        )]));
        let g = EgressGate::new(Arc::new(p), r.clone());
        g.check_host("cached.example", 443).unwrap();
        g.check_host("cached.example", 443).unwrap();
        g.check_host("cached.example", 443).unwrap();
        assert_eq!(r.calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn empty_resolver_answer_is_denial() {
        let p = GuestNetworkPolicy {
            allow_destinations: vec![AllowedDestination::DomainName {
                name: "missing.example".into(),
                reresolve_secs: 0,
                ports: vec![443],
            }],
            ..Default::default()
        };
        let r = Arc::new(FakeResolver::with(&[("missing.example", &[])]));
        let g = EgressGate::new(Arc::new(p), r);
        assert_eq!(
            g.check_host("missing.example", 443),
            Err(BlockReason::NotOnAllowList)
        );
    }

    #[test]
    fn host_lookup_is_case_insensitive() {
        let p = GuestNetworkPolicy {
            allow_destinations: vec![AllowedDestination::DomainName {
                name: "api.example.com".into(),
                reresolve_secs: 0,
                ports: vec![443],
            }],
            ..Default::default()
        };
        let r = Arc::new(FakeResolver::with(&[(
            "API.Example.COM",
            &["93.184.216.34"],
        )]));
        let g = EgressGate::new(Arc::new(p), r);
        assert!(g.check_host("API.Example.COM", 443).is_ok());
    }

    #[test]
    fn shared_counters_are_visible_to_both_sides() {
        let p = policy_allowing_v4(Ipv4Addr::new(1, 1, 1, 0), 24, vec![443]);
        let counters = Arc::new(NetworkUsageCounters::default());
        let g = EgressGate::with_counters(
            Arc::new(p),
            Arc::new(FakeResolver::default()),
            counters.clone(),
        );
        g.check_destination(ip("1.1.1.5"), 443);
        g.check_destination(ip("8.8.8.8"), 443);
        // Same counters read from outside the gate.
        assert_eq!(counters.connections_opened(), 1);
        assert_eq!(counters.blocked_by_policy(), 1);
    }
}
