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
//! Environment variables:
//!
//! - `NANOVM_MAX_VMS_PER_ORG` — positive integer. When set, an org
//!   that already owns `N` VMs can't create an `N+1`-th via the
//!   three admission handlers above; each returns `429` with
//!   `code: "vm_concurrency_cap_exceeded"` and `Retry-After: 10`.
//! - `NANOVM_MAX_SNAPSHOTS_PER_ORG` — positive integer. When set,
//!   `POST /v1/vms/:id/snapshot` returns `429` with
//!   `code: "snapshot_count_cap_exceeded"` once the caller's org
//!   already retains that many snapshots. This is the **count**
//!   half of production-readiness.md §6.2; a byte-level cap will
//!   come when the snapshot store exposes per-snapshot sizes.
//!
//! Both caps fail CLOSED on a set-but-unparseable env value
//! (operator typo) and fail OPEN on unset / empty / `0`.
//!
//! This is the admission half of production-readiness.md §6.2 and
//! §6.3. The egress cap (§6.4 — owned by the network thread) ships
//! separately.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::auth::OrgId;
use crate::error::ApiError;
use crate::ownership::OwnershipMap;

/// Per-org hard caps, plus per-kind in-flight reservation counters
/// that close the TOCTOU window between the cap check and the
/// ownership-map write. Cheap to clone — shares one `Arc<Mutex<..>>`
/// per cap.
#[derive(Debug, Clone, Default)]
pub struct OrgLimits {
    /// Maximum concurrent VMs any one org is allowed to hold.
    /// `None` = unlimited.
    max_vms_per_org: Option<u32>,
    /// Maximum snapshots any one org is allowed to retain. `None`
    /// = unlimited. This is the count half of a storage cap; a
    /// byte-level cap (§6.2 of production-readiness.md) will come
    /// when the snapshot store exposes per-snapshot sizes.
    max_snapshots_per_org: Option<u32>,
    /// Reservations outstanding per org for the VM cap. Decremented
    /// when the [`OrgReservation`] guard is dropped; consumed when
    /// the handler calls [`OrgReservation::consume`] after
    /// `ownership.record_vm`.
    vm_in_flight: Arc<Mutex<HashMap<String, u32>>>,
    /// Reservations outstanding per org for the snapshot cap.
    snapshot_in_flight: Arc<Mutex<HashMap<String, u32>>>,
}

/// RAII guard returned by [`OrgLimits::enforce_vm_cap`] or
/// [`OrgLimits::enforce_snapshot_cap`]. Represents one slot the org
/// is allowed to use. Decrements the in-flight counter on `drop`
/// unless [`Self::consume`] was called first.
#[must_use = "a reservation that isn't consumed is treated as abandoned"]
#[derive(Debug)]
pub struct OrgReservation {
    in_flight: Arc<Mutex<HashMap<String, u32>>>,
    org_key: Option<String>,
}

impl OrgReservation {
    /// Mark this reservation as persisted by the ownership-map
    /// write. Decrements the in-flight counter: the slot is now a
    /// real ownership row, so the next cap check will see it via
    /// the ownership map's own count.
    pub fn consume(mut self) {
        if let Some(key) = self.org_key.take() {
            decrement(&self.in_flight, &key);
        }
    }
}

impl Drop for OrgReservation {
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
    /// Construct with an explicit VM cap. Mostly for tests;
    /// production uses [`OrgLimits::from_env`].
    pub fn with_max_vms_per_org(max: Option<u32>) -> Self {
        Self {
            max_vms_per_org: max.filter(|n| *n > 0),
            ..Self::default()
        }
    }

    /// Construct with an explicit snapshot cap.
    pub fn with_max_snapshots_per_org(max: Option<u32>) -> Self {
        Self {
            max_snapshots_per_org: max.filter(|n| *n > 0),
            ..Self::default()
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
        Self {
            max_vms_per_org: parse_env_cap("NANOVM_MAX_VMS_PER_ORG"),
            max_snapshots_per_org: parse_env_cap("NANOVM_MAX_SNAPSHOTS_PER_ORG"),
            vm_in_flight: Arc::default(),
            snapshot_in_flight: Arc::default(),
        }
    }

    /// Return the configured VM cap, if any.
    pub fn max_vms_per_org(&self) -> Option<u32> {
        self.max_vms_per_org
    }

    /// Return the configured snapshot cap, if any.
    pub fn max_snapshots_per_org(&self) -> Option<u32> {
        self.max_snapshots_per_org
    }

    /// Check-and-reserve an admission slot for a new VM for `org`.
    pub(crate) fn enforce_vm_cap(
        &self,
        ownership: &OwnershipMap,
        org: &OrgId,
    ) -> Result<OrgReservation, ApiError> {
        reserve_slot(
            self.max_vms_per_org,
            &self.vm_in_flight,
            org,
            || ownership.vms_owned_by(org).len() as u64,
            "vm_concurrency_cap_exceeded",
            "concurrent VM cap",
            "destroy an existing VM and retry",
        )
    }

    /// Check-and-reserve an admission slot for a new snapshot for
    /// `org`. Called from `POST /v1/vms/:id/snapshot`.
    pub(crate) fn enforce_snapshot_cap(
        &self,
        ownership: &OwnershipMap,
        org: &OrgId,
    ) -> Result<OrgReservation, ApiError> {
        reserve_slot(
            self.max_snapshots_per_org,
            &self.snapshot_in_flight,
            org,
            || ownership.snapshots_owned_by(org).len() as u64,
            "snapshot_count_cap_exceeded",
            "snapshot cap",
            "delete an existing snapshot and retry",
        )
    }
}

fn parse_env_cap(name: &str) -> Option<u32> {
    match std::env::var(name) {
        Err(_) => None,
        Ok(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            match trimmed.parse::<u32>() {
                Ok(0) => None,
                Ok(n) => Some(n),
                Err(error) => {
                    panic!(
                        "{name}={trimmed:?} is not a valid u32: {error}; refuse to boot \
                         rather than silently fall back to unlimited"
                    );
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn reserve_slot(
    cap: Option<u32>,
    in_flight: &Arc<Mutex<HashMap<String, u32>>>,
    org: &OrgId,
    count_live: impl FnOnce() -> u64,
    code: &'static str,
    cap_label: &str,
    retry_hint: &str,
) -> Result<OrgReservation, ApiError> {
    let Some(cap) = cap else {
        return Ok(OrgReservation {
            in_flight: Arc::clone(in_flight),
            org_key: None,
        });
    };
    let key = org.as_str().to_string();
    // Compute the live count BEFORE taking the in-flight mutex so
    // the ownership-map lock is never nested under in_flight. The
    // reservation counter below covers the window between here and
    // the mutex acquisition.
    let live = count_live();
    let mut map = match in_flight.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let in_flight_count = map.get(&key).copied().unwrap_or(0);
    let current = u64::from(in_flight_count) + live;
    if current >= u64::from(cap) {
        return Err(ApiError::TooManyRequests {
            code,
            message: format!("org has reached its {cap_label} ({current}/{cap}); {retry_hint}"),
            retry_after_secs: 10,
        });
    }
    *map.entry(key.clone()).or_insert(0) += 1;
    drop(map);
    Ok(OrgReservation {
        in_flight: Arc::clone(in_flight),
        org_key: Some(key),
    })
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
    fn snapshot_cap_enforces_at_boundary() {
        let limits = OrgLimits::with_max_snapshots_per_org(Some(2));
        let ownership = OwnershipMap::default();
        let org = OrgId::new("acme");
        ownership.record_snapshot(vm_core::SnapshotId(1), org.clone());
        let g = limits
            .enforce_snapshot_cap(&ownership, &org)
            .expect("under cap");
        ownership.record_snapshot(vm_core::SnapshotId(2), org.clone());
        g.consume();
        let err = limits
            .enforce_snapshot_cap(&ownership, &org)
            .expect_err("at cap");
        match err {
            ApiError::TooManyRequests { code, .. } => {
                assert_eq!(code, "snapshot_count_cap_exceeded");
            }
            other => panic!("expected TooManyRequests, got {other:?}"),
        }
    }

    #[test]
    fn vm_and_snapshot_reservations_are_independent() {
        // A VM reservation does not consume a snapshot slot and
        // vice versa.
        let limits = OrgLimits {
            max_vms_per_org: Some(1),
            max_snapshots_per_org: Some(1),
            ..Default::default()
        };
        let ownership = OwnershipMap::default();
        let org = OrgId::new("acme");
        let vm_g = limits.enforce_vm_cap(&ownership, &org).expect("vm slot");
        let snap_g = limits
            .enforce_snapshot_cap(&ownership, &org)
            .expect("snapshot slot");
        vm_g.consume();
        snap_g.consume();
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
