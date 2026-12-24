//! Per-org hard caps applied at admission to `create_vm`, `restore_snapshot`
//! and `fork_snapshot`.
//!
//! The existing `ForkQuota` (`crates/control-plane/src/fork_quota.rs`)
//! is a token-bucket **rate** limit over the `/fork` route. This module
//! owns the **concurrency** half: how many VMs any one org is allowed
//! to have alive at the same time. The two caps are independent: an
//! org can be well under its RPS and still be at its concurrency
//! ceiling, and vice versa.
//!
//! The cap is read from the environment at process startup
//! ([`OrgLimits::from_env`]) and applied against
//! [`crate::ownership::OwnershipMap::vms_owned_by`]. A missing or
//! `0` value means "unlimited" — single-tenant deployments and
//! anyone running in auth-off mode keep working byte-for-byte. A
//! set-but-unparseable value **panics at startup** so an operator's
//! typo cannot silently become "unlimited" in production.
//!
//! Concurrency safety: the cap is admission-only, but the ownership
//! map reflects records that are already live. A naïve
//! "check then record" has a TOCTOU window where N concurrent
//! requests from the same org can each observe `len() == cap-1` and
//! then each insert, overshooting by `N-1`. [`OrgLimits::enforce_vm_cap`]
//! closes that window by holding a short per-process lock while it
//! reads `vms_owned_by` plus an in-flight counter and increments
//! the in-flight counter inside the same critical section. The
//! returned [`VmReservation`] guard decrements the in-flight counter
//! on `drop`; the handler calls [`VmReservation::consume`] once
//! `ownership.record_vm` has persisted the slot, so the counter
//! stays bounded by `vms_owned_by(org).len() + in_flight`.
//!
//! **Warm-pool note**: the warm pool creates children that are owned
//! by the control plane, not by a tenant org. Warm-pool entries are
//! **not** charged against `max_vms_per_org`; only the tenant-facing
//! `POST /v1/vms`, `POST /v1/snapshots/:id/restore` and
//! `POST /v1/snapshots/:id/fork` admission paths call
//! [`OrgLimits::enforce_vm_cap`]. The warm pool is a system-owned
//! cache whose total size is bounded by its own configuration, not
//! by any per-tenant knob.
//!
//! Environment variable:
//!
//! - `NANOVM_MAX_VMS_PER_ORG` — positive integer. When set, an org
//!   that already owns `N` VMs can't create an `N+1`-th via the
//!   three admission handlers above; each returns `429` with
//!   `code: "vm_concurrency_cap_exceeded"` and `Retry-After: 10`.
//!
//! This is the admission half of production-readiness.md §6.3
//! (per-org concurrent-VM cap). The storage cap (§6.2) and egress
//! cap (§6.4 — owned by the network thread) ship in separate PRs.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::auth::OrgId;
use crate::error::ApiError;
use crate::ownership::OwnershipMap;

/// Per-org hard caps, plus an in-flight reservation counter that
/// closes the TOCTOU window between the cap check and
/// `ownership.record_vm`. Cheap to clone — shares a single
/// `Arc<Mutex<..>>`.
#[derive(Debug, Clone, Default)]
pub struct OrgLimits {
    /// Maximum concurrent VMs any one org is allowed to hold.
    /// `None` = unlimited.
    max_vms_per_org: Option<u32>,
    /// Count of reservations outstanding per org: VMs that passed
    /// the cap check but haven't yet been inserted into the
    /// ownership map. Decremented when the [`VmReservation`] guard
    /// is dropped; consumed (not decremented) when the handler
    /// calls [`VmReservation::consume`] after
    /// `ownership.record_vm`.
    in_flight: Arc<Mutex<HashMap<String, u32>>>,
}

/// RAII guard returned by [`OrgLimits::enforce_vm_cap`]. Represents
/// one slot the org is allowed to use. Decrements the in-flight
/// counter on `drop` unless [`Self::consume`] was called first.
#[must_use = "a reservation that isn't consumed is treated as abandoned"]
#[derive(Debug)]
pub struct VmReservation {
    in_flight: Arc<Mutex<HashMap<String, u32>>>,
    org_key: Option<String>,
}

impl VmReservation {
    /// Mark this reservation as persisted by
    /// `ownership.record_vm`. Decrements the in-flight counter: the
    /// slot is now a real ownership row, so the next
    /// `enforce_vm_cap` will see it via `vms_owned_by`.
    pub fn consume(mut self) {
        if let Some(key) = self.org_key.take() {
            decrement(&self.in_flight, &key);
        }
    }
}

impl Drop for VmReservation {
    fn drop(&mut self) {
        if let Some(key) = self.org_key.take() {
            decrement(&self.in_flight, &key);
        }
    }
}

fn decrement(map: &Arc<Mutex<HashMap<String, u32>>>, key: &str) {
    if let Ok(mut inner) = map.lock() {
        if let Some(entry) = inner.get_mut(key) {
            *entry = entry.saturating_sub(1);
            if *entry == 0 {
                inner.remove(key);
            }
        }
    }
}

impl OrgLimits {
    /// Construct with an explicit cap. Mostly for tests; production
    /// uses [`OrgLimits::from_env`].
    pub fn with_max_vms_per_org(max: Option<u32>) -> Self {
        Self {
            max_vms_per_org: max.filter(|n| *n > 0),
            in_flight: Arc::default(),
        }
    }

    /// Read [`OrgLimits`] from the environment.
    ///
    /// - Unset → `None` (unlimited).
    /// - Empty / `0` → `None` (unlimited; explicit "off" shape).
    /// - Positive integer → `Some(n)`.
    /// - **Set but unparseable** → **panic**. Fail-closed on an
    ///   operator typo (`NANOVM_MAX_VMS_PER_ORG=10O`), because
    ///   silently falling back to "unlimited" would turn a tightened
    ///   deployment into an unlimited one without any visible signal.
    pub fn from_env() -> Self {
        let max_vms_per_org = match std::env::var("NANOVM_MAX_VMS_PER_ORG") {
            Err(_) => None,
            Ok(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    match trimmed.parse::<u32>() {
                        Ok(0) => None,
                        Ok(n) => Some(n),
                        Err(error) => {
                            panic!(
                                "NANOVM_MAX_VMS_PER_ORG={trimmed:?} is not a valid u32: \
                                 {error}; refuse to boot rather than silently fall back to \
                                 unlimited"
                            );
                        }
                    }
                }
            }
        };
        Self {
            max_vms_per_org,
            in_flight: Arc::default(),
        }
    }

    /// Return the configured cap, if any.
    pub fn max_vms_per_org(&self) -> Option<u32> {
        self.max_vms_per_org
    }

    /// Check-and-reserve an admission slot for `org`. Returns a
    /// [`VmReservation`] guard that holds the slot until the handler
    /// calls `.consume()` after a successful `ownership.record_vm`,
    /// or until `drop` releases it on any error path.
    ///
    /// When no cap is set this is still cheap: it takes the mutex
    /// once, reads the in-flight count, and returns a guard that
    /// decrements nothing because `org_key` is `None`.
    pub(crate) fn enforce_vm_cap(
        &self,
        ownership: &OwnershipMap,
        org: &OrgId,
    ) -> Result<VmReservation, ApiError> {
        let Some(cap) = self.max_vms_per_org else {
            return Ok(VmReservation {
                in_flight: Arc::clone(&self.in_flight),
                org_key: None,
            });
        };
        let key = org.as_str().to_string();
        let mut map = match self.in_flight.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let in_flight_count = map.get(&key).copied().unwrap_or(0);
        // `vms_owned_by` is counted outside the ownership-map's own
        // lock, but inside ours: a concurrent record/forget from
        // another handler can only move the number by one before we
        // insert our reservation, and the + in_flight accounting is
        // what covers the gap between check and record.
        let current = u64::from(in_flight_count) + ownership.vms_owned_by(org).len() as u64;
        if current >= u64::from(cap) {
            return Err(ApiError::TooManyRequests {
                code: "vm_concurrency_cap_exceeded",
                message: format!(
                    "org has reached its concurrent VM cap ({current}/{cap}); \
                     destroy an existing VM and retry"
                ),
                retry_after_secs: 10,
            });
        }
        *map.entry(key.clone()).or_insert(0) += 1;
        drop(map);
        Ok(VmReservation {
            in_flight: Arc::clone(&self.in_flight),
            org_key: Some(key),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::OrgId;
    use crate::ownership::OwnershipMap;
    use std::sync::Arc as StdArc;
    use std::thread;
    use vm_core::VmId;

    #[test]
    fn unlimited_by_default() {
        let limits = OrgLimits::default();
        let ownership = OwnershipMap::default();
        let org = OrgId::new("acme");
        for id in 1..=100u64 {
            ownership.record_vm(VmId(id), org.clone());
        }
        let guard = limits.enforce_vm_cap(&ownership, &org).expect("unlimited");
        guard.consume();
    }

    #[test]
    fn enforces_cap_at_boundary() {
        let limits = OrgLimits::with_max_vms_per_org(Some(3));
        let ownership = OwnershipMap::default();
        let org = OrgId::new("acme");
        ownership.record_vm(VmId(1), org.clone());
        ownership.record_vm(VmId(2), org.clone());
        let g = limits
            .enforce_vm_cap(&ownership, &org)
            .expect("under cap: 2 < 3");
        ownership.record_vm(VmId(3), org.clone());
        g.consume();
        let err = limits
            .enforce_vm_cap(&ownership, &org)
            .expect_err("at cap: 3 >= 3");
        match err {
            ApiError::TooManyRequests {
                code,
                retry_after_secs,
                ..
            } => {
                assert_eq!(code, "vm_concurrency_cap_exceeded");
                assert_eq!(retry_after_secs, 10);
            }
            other => panic!("expected TooManyRequests, got {other:?}"),
        }
    }

    #[test]
    fn cap_is_per_org() {
        let limits = OrgLimits::with_max_vms_per_org(Some(1));
        let ownership = OwnershipMap::default();
        let acme = OrgId::new("acme");
        let widgets = OrgId::new("widgets");
        ownership.record_vm(VmId(1), acme.clone());
        let g = limits
            .enforce_vm_cap(&ownership, &widgets)
            .expect("widgets has no VMs, cap does not apply");
        g.consume();
    }

    #[test]
    fn dropped_reservation_releases_slot() {
        let limits = OrgLimits::with_max_vms_per_org(Some(1));
        let ownership = OwnershipMap::default();
        let org = OrgId::new("acme");
        {
            let _g = limits.enforce_vm_cap(&ownership, &org).expect("first slot");
            let err = limits.enforce_vm_cap(&ownership, &org).expect_err("full");
            assert!(matches!(err, ApiError::TooManyRequests { .. }));
        }
        let g = limits.enforce_vm_cap(&ownership, &org).expect("free");
        g.consume();
    }

    #[test]
    fn concurrent_admissions_respect_the_cap() {
        let limits = StdArc::new(OrgLimits::with_max_vms_per_org(Some(5)));
        let ownership = StdArc::new(OwnershipMap::default());
        let org = OrgId::new("acme");
        let threads = 32;
        let mut handles = Vec::with_capacity(threads);
        for _ in 0..threads {
            let limits = StdArc::clone(&limits);
            let ownership = StdArc::clone(&ownership);
            let org = org.clone();
            handles.push(thread::spawn(move || {
                limits.enforce_vm_cap(&ownership, &org)
            }));
        }
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let successes = results.iter().filter(|r| r.is_ok()).count();
        assert_eq!(
            successes, 5,
            "exactly `cap` admissions should succeed; got {successes}"
        );
        let _ok_guards: Vec<_> = results.into_iter().filter_map(Result::ok).collect();
        assert!(matches!(
            limits.enforce_vm_cap(&ownership, &org),
            Err(ApiError::TooManyRequests { .. })
        ));
    }

    #[test]
    fn parsing_edge_cases() {
        fn parse(raw: &str) -> Result<Option<u32>, String> {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            trimmed
                .parse::<u32>()
                .map(|n| if n == 0 { None } else { Some(n) })
                .map_err(|e| e.to_string())
        }
        assert_eq!(parse("0").unwrap(), None);
        assert_eq!(parse("").unwrap(), None);
        assert_eq!(parse("  42 ").unwrap(), Some(42));
        assert!(parse("not a number").is_err());
    }
}
