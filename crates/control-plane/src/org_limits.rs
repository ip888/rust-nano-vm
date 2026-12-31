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
//! - `NANOVM_MAX_FORKS_PER_ORG_PER_MONTH` — positive integer. A
//!   **monthly usage budget**: hard cap on the number of
//!   fork-equivalent VM starts (`create_vm`, `restore_snapshot`,
//!   `fork_snapshot`) an org may initiate in a UTC calendar month.
//!   This is the operator-level spend-cap shape: in abstract
//!   fork-units today, 1:1 convertible to dollars once pricing is
//!   set. Over the cap → `429` with `code:
//!   "monthly_fork_budget_exceeded"` and `Retry-After` = seconds
//!   until the start of the next UTC month. **Known limitation**:
//!   the counter is in-memory and resets on control-plane restart;
//!   persistence lands in a follow-up tied to the billing store.
//!
//! All three caps fail CLOSED on a set-but-unparseable env value
//! (operator typo) and fail OPEN on unset / empty / `0`.
//!
//! This is the admission half of production-readiness.md §6.2, §6.3
//! and §7.7 (customer spend cap). The egress cap (§6.4 — owned by
//! the network thread) ships separately.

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
    /// = unlimited. This is the count half of a storage cap; the
    /// byte-level cap below is the other half.
    max_snapshots_per_org: Option<u32>,
    /// Maximum total snapshot bytes any one org is allowed to
    /// retain. `None` = unlimited. Enforced on admission to
    /// `POST /v1/vms/:id/snapshot`: if the sum of the caller's
    /// already-retained snapshot sizes is at or over the cap, the
    /// new snapshot is refused with 429
    /// `snapshot_bytes_cap_exceeded`. Covers the byte half of
    /// production-readiness.md §6.2.
    max_bytes_per_org: Option<u64>,
    /// Maximum fork-equivalent VM starts an org may initiate per
    /// UTC calendar month. `None` = unlimited. In-memory counter
    /// resets on restart; see the module doc.
    max_forks_per_org_per_month: Option<u64>,
    /// Reservations outstanding per org for the VM cap. Decremented
    /// when the [`OrgReservation`] guard is dropped; consumed when
    /// the handler calls [`OrgReservation::consume`] after
    /// `ownership.record_vm`.
    vm_in_flight: Arc<Mutex<HashMap<String, u32>>>,
    /// Reservations outstanding per org for the snapshot cap.
    snapshot_in_flight: Arc<Mutex<HashMap<String, u32>>>,
    /// Per-org monthly fork counter. Keyed by org id; value is
    /// `(year_month_key, count_so_far)`. Reset on month change.
    monthly_fork_usage: Arc<Mutex<HashMap<String, MonthlyFork>>>,
    /// Optional on-disk path to persist `monthly_fork_usage`
    /// across control-plane restarts. `None` = in-memory only
    /// (counter resets on restart; documented launch gap). When
    /// set via `NANOVM_MONTHLY_USAGE_PATH`, every successful
    /// increment is written through as an atomic JSON dump
    /// (tempfile + rename). Cross-replica coordination is still a
    /// gap: two replicas pointing at the same file will stomp
    /// each other; use a shared SQLite / Postgres backing once
    /// multiple replicas run.
    monthly_fork_usage_path: Option<std::path::PathBuf>,
    /// Serialises on-disk write-through so two concurrent
    /// admissions can't race: without it, admission A (view
    /// `{org: N+1}`) could rename-after admission B (view
    /// `{org: N+2}`), silently losing B's increment on disk.
    /// Each holder re-snapshots the counter inside this
    /// critical section, so the disk always converges to the
    /// most recent state at the time of its serialization slot.
    monthly_fork_persist_lock: Arc<Mutex<()>>,
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
struct MonthlyFork {
    /// `year * 100 + month` (e.g. 2027_01). Reset trigger: the key
    /// changes.
    year_month: u32,
    /// Fork-equivalent operations in this calendar month so far.
    count: u64,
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

/// RAII guard returned by [`OrgLimits::enforce_monthly_fork_budget`].
/// The monthly counter has already been incremented when this value
/// is handed out; dropping without [`Self::consume`] refunds the
/// increment so a fork that is admitted but then fails (hypervisor
/// error, backing-store lookup, OOM) does not permanently charge the
/// org's monthly spend cap.
#[must_use = "a budget token that isn't consumed is treated as a failed fork and refunded"]
#[derive(Debug)]
pub struct BudgetToken {
    usage: Arc<Mutex<HashMap<String, MonthlyFork>>>,
    org_key: Option<String>,
    year_month: u32,
}

impl BudgetToken {
    /// Mark the fork as successfully admitted. Keeps the increment.
    pub fn consume(mut self) {
        self.org_key.take();
    }
}

impl Drop for BudgetToken {
    fn drop(&mut self) {
        let Some(key) = self.org_key.take() else {
            return;
        };
        let Ok(mut inner) = self.usage.lock() else {
            return;
        };
        if let Some(entry) = inner.get_mut(&key) {
            // Only refund if we're still in the same month window:
            // a month rollover between charge and drop would have
            // reset the counter, and refunding then would underflow
            // the new month's budget.
            if entry.year_month == self.year_month {
                entry.count = entry.count.saturating_sub(1);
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

    /// Construct with an explicit monthly fork budget.
    pub fn with_max_forks_per_org_per_month(max: Option<u64>) -> Self {
        Self {
            max_forks_per_org_per_month: max.filter(|n| *n > 0),
            ..Self::default()
        }
    }

    /// Construct with an explicit byte-level snapshot cap.
    pub fn with_max_bytes_per_org(max: Option<u64>) -> Self {
        Self {
            max_bytes_per_org: max.filter(|n| *n > 0),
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
        let monthly_fork_usage_path = std::env::var("NANOVM_MONTHLY_USAGE_PATH")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .map(std::path::PathBuf::from);
        let monthly_fork_usage = match &monthly_fork_usage_path {
            Some(path) => load_monthly_fork_usage(path),
            None => HashMap::new(),
        };
        Self {
            max_vms_per_org: parse_env_cap("NANOVM_MAX_VMS_PER_ORG"),
            max_snapshots_per_org: parse_env_cap("NANOVM_MAX_SNAPSHOTS_PER_ORG"),
            max_forks_per_org_per_month: parse_env_cap_u64("NANOVM_MAX_FORKS_PER_ORG_PER_MONTH"),
            max_bytes_per_org: parse_env_cap_u64("NANOVM_MAX_BYTES_PER_ORG"),
            vm_in_flight: Arc::default(),
            snapshot_in_flight: Arc::default(),
            monthly_fork_usage: Arc::new(Mutex::new(monthly_fork_usage)),
            monthly_fork_usage_path,
            monthly_fork_persist_lock: Arc::default(),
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

    /// Return the configured monthly fork budget, if any.
    pub fn max_forks_per_org_per_month(&self) -> Option<u64> {
        self.max_forks_per_org_per_month
    }

    /// Return the configured byte-level snapshot cap, if any.
    pub fn max_bytes_per_org(&self) -> Option<u64> {
        self.max_bytes_per_org
    }

    /// Admission check for `POST /v1/vms/:id/snapshot` on the byte
    /// axis. Refuses when the caller's already-retained snapshot
    /// bytes meet or exceed `max_bytes_per_org`. `current_bytes` is
    /// computed lazily via the supplied closure so unlimited orgs
    /// don't walk the snapshot store on every admission.
    pub(crate) fn enforce_bytes_cap<F>(&self, current_bytes: F) -> Result<(), ApiError>
    where
        F: FnOnce() -> u64,
    {
        let Some(cap) = self.max_bytes_per_org else {
            return Ok(());
        };
        let used = current_bytes();
        if used >= cap {
            return Err(ApiError::TooManyRequests {
                code: "snapshot_bytes_cap_exceeded",
                message: format!(
                    "org has reached its snapshot byte cap ({used}/{cap}); delete an existing \
                     snapshot and retry"
                ),
                retry_after_secs: 10,
            });
        }
        Ok(())
    }

    /// Record one fork-equivalent VM start for `org`. If the org is
    /// already at its monthly budget, return `Err(TooManyRequests)`
    /// WITHOUT incrementing. On the first call of a new UTC month
    /// the per-org counter resets automatically.
    ///
    /// Called from the three VM-start handlers (`create_vm`,
    /// `restore_snapshot`, `fork_snapshot`) after the other caps so
    /// a user's monthly budget is only consumed on forks that would
    /// otherwise have been admitted.
    pub(crate) fn enforce_monthly_fork_budget(&self, org: &OrgId) -> Result<BudgetToken, ApiError> {
        let Some(cap) = self.max_forks_per_org_per_month else {
            return Ok(BudgetToken {
                usage: Arc::clone(&self.monthly_fork_usage),
                org_key: None,
                year_month: 0,
            });
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let secs = now.as_secs();
        let (y, m, _) = crate::time::civil_from_days((secs / 86_400) as i64);
        let year_month = (y.max(0) as u32) * 100 + m;
        let key = org.as_str().to_string();
        let mut map = match self.monthly_fork_usage.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let entry = map.entry(key.clone()).or_insert(MonthlyFork {
            year_month,
            count: 0,
        });
        if entry.year_month != year_month {
            entry.year_month = year_month;
            entry.count = 0;
        }
        if entry.count >= cap {
            let used = entry.count;
            drop(map);
            let retry_after_secs = seconds_until_next_utc_month(secs);
            return Err(ApiError::TooManyRequests {
                code: "monthly_fork_budget_exceeded",
                message: format!(
                    "org has reached its monthly fork budget ({used}/{cap}); budget resets at \
                     the start of the next UTC month"
                ),
                retry_after_secs,
            });
        }
        entry.count += 1;
        drop(map);
        // Persist each admission on its own serialization slot so
        // two concurrent writers don't race rename-after-rename
        // and lose a count. Inside the persist critical section
        // we re-read the counter map: that way whichever writer
        // reaches the disk second dumps the strictly-more-recent
        // state, so the file always converges to the latest view.
        //
        // The persist lock does NOT guard admission itself — only
        // disk I/O. A disk stall slows the write-through queue
        // but never refuses a legitimate fork.
        if let Some(path) = self.monthly_fork_usage_path.clone() {
            let persist_lock = Arc::clone(&self.monthly_fork_persist_lock);
            let usage = Arc::clone(&self.monthly_fork_usage);
            let _persist_guard = match persist_lock.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            let snapshot = match usage.lock() {
                Ok(guard) => guard.clone(),
                Err(poisoned) => poisoned.into_inner().clone(),
            };
            if let Err(error) = persist_monthly_fork_usage(&path, &snapshot) {
                tracing::warn!(
                    path = %path.display(),
                    error = %error,
                    "monthly_fork_usage: write-through failed; counter remains in memory"
                );
            }
        }
        Ok(BudgetToken {
            usage: Arc::clone(&self.monthly_fork_usage),
            org_key: Some(key),
            year_month,
        })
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

fn load_monthly_fork_usage(path: &std::path::Path) -> HashMap<String, MonthlyFork> {
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<HashMap<String, MonthlyFork>>(&bytes) {
            Ok(map) => {
                tracing::info!(
                    path = %path.display(),
                    orgs = map.len(),
                    "monthly_fork_usage: loaded from disk"
                );
                map
            }
            Err(error) => {
                // Corrupt file. Start fresh rather than refuse to
                // boot — the file is a convenience, not a source
                // of truth. A rename-aside keeps the old bytes
                // around for forensics.
                let aside = path.with_extension("corrupt");
                let _ = std::fs::rename(path, &aside);
                tracing::warn!(
                    path = %path.display(),
                    aside = %aside.display(),
                    error = %error,
                    "monthly_fork_usage: file was unparseable; renamed aside and starting empty"
                );
                HashMap::new()
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                error = %error,
                "monthly_fork_usage: read failed; starting empty"
            );
            HashMap::new()
        }
    }
}

fn persist_monthly_fork_usage(
    path: &std::path::Path,
    snapshot: &HashMap<String, MonthlyFork>,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let bytes = serde_json::to_vec(snapshot)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    // Atomic replace: write to a sibling tempfile then rename.
    // A crash between write and rename leaves the old file
    // intact.
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, &bytes)?;
    std::fs::rename(&tmp, path)
}

fn seconds_until_next_utc_month(now_secs: u64) -> u64 {
    let days = (now_secs / 86_400) as i64;
    let (y, m, _) = crate::time::civil_from_days(days);
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    // Days from epoch to the first of the next month. Scan forward
    // day-by-day from `days` until the (year, month) key changes to
    // (ny, nm). Bounded by ~31 iterations, cheaper than a
    // closed-form inverse.
    let mut probe = days;
    loop {
        probe += 1;
        let (py, pm, _) = crate::time::civil_from_days(probe);
        if py == ny && pm == nm {
            break;
        }
    }
    let next_month_start_secs = probe as u64 * 86_400;
    next_month_start_secs.saturating_sub(now_secs)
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

fn parse_env_cap_u64(name: &str) -> Option<u64> {
    match std::env::var(name) {
        Err(_) => None,
        Ok(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            match trimmed.parse::<u64>() {
                Ok(0) => None,
                Ok(n) => Some(n),
                Err(error) => {
                    panic!(
                        "{name}={trimmed:?} is not a valid u64: {error}; refuse to boot \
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
    fn monthly_fork_budget_blocks_once_reached() {
        let limits = OrgLimits::with_max_forks_per_org_per_month(Some(3));
        let org = OrgId::new("acme");
        limits
            .enforce_monthly_fork_budget(&org)
            .expect("1st")
            .consume();
        limits
            .enforce_monthly_fork_budget(&org)
            .expect("2nd")
            .consume();
        limits
            .enforce_monthly_fork_budget(&org)
            .expect("3rd")
            .consume();
        let err = limits
            .enforce_monthly_fork_budget(&org)
            .expect_err("4th blocked");
        match err {
            ApiError::TooManyRequests {
                code,
                retry_after_secs,
                ..
            } => {
                assert_eq!(code, "monthly_fork_budget_exceeded");
                let _ = retry_after_secs;
            }
            other => panic!("expected TooManyRequests, got {other:?}"),
        }
    }

    #[test]
    fn bytes_cap_unlimited_is_noop() {
        let limits = OrgLimits::default();
        limits
            .enforce_bytes_cap(|| panic!("closure must not run when no cap is set"))
            .expect("no cap → ok");
    }

    #[test]
    fn bytes_cap_allows_below_and_refuses_at_cap() {
        let limits = OrgLimits::with_max_bytes_per_org(Some(1024));
        limits.enforce_bytes_cap(|| 512).expect("below cap");
        limits.enforce_bytes_cap(|| 1023).expect("just below cap");
        let err = limits
            .enforce_bytes_cap(|| 1024)
            .expect_err("at cap refuses");
        match err {
            ApiError::TooManyRequests {
                code,
                retry_after_secs,
                ..
            } => {
                assert_eq!(code, "snapshot_bytes_cap_exceeded");
                assert_eq!(retry_after_secs, 10);
            }
            other => panic!("expected TooManyRequests, got {other:?}"),
        }
    }

    #[test]
    fn monthly_fork_usage_concurrent_writes_converge_to_latest() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "rust-nano-vm-monthly-fork-concurrent-{}-{n}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);

        let limits = OrgLimits {
            max_forks_per_org_per_month: Some(1000),
            monthly_fork_usage_path: Some(path.clone()),
            ..OrgLimits::default()
        };
        let limits = Arc::new(limits);

        // 8 threads each firing 25 admissions concurrently.
        // Without the persist lock, two write-throughs can rename
        // out of order and leave an older view on disk; with the
        // fix the on-disk count must match the in-memory count.
        let mut handles = Vec::new();
        for t in 0..8 {
            let limits = Arc::clone(&limits);
            let org = OrgId::new(format!("race-org-{t}"));
            handles.push(std::thread::spawn(move || {
                for _ in 0..25 {
                    limits
                        .enforce_monthly_fork_budget(&org)
                        .expect("under cap")
                        .consume();
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        // Read back from disk; sum must equal 8 * 25 = 200.
        let on_disk = load_monthly_fork_usage(&path);
        let on_disk_sum: u64 = on_disk.values().map(|m| m.count).sum();
        assert_eq!(on_disk_sum, 200, "on-disk sum lost admissions: {on_disk:?}");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn monthly_fork_usage_persists_across_restart() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "rust-nano-vm-monthly-fork-{}-{n}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);

        // First "process lifetime": record two forks against cap=3.
        let limits = OrgLimits {
            max_forks_per_org_per_month: Some(3),
            monthly_fork_usage_path: Some(path.clone()),
            ..OrgLimits::default()
        };
        let org = OrgId::new("persist-acme");
        limits
            .enforce_monthly_fork_budget(&org)
            .expect("1st")
            .consume();
        limits
            .enforce_monthly_fork_budget(&org)
            .expect("2nd")
            .consume();

        // Second "process lifetime": construct a fresh OrgLimits
        // and have it load the on-disk counter. The third fork
        // succeeds, the fourth is blocked — proves the counter
        // survived restart.
        let loaded = HashMap::from([(
            "preserved".to_string(),
            MonthlyFork {
                year_month: 0,
                count: 0,
            },
        )]);
        let _ = loaded; // silence unused-var when the assertion below fires
        let rebooted = OrgLimits {
            max_forks_per_org_per_month: Some(3),
            monthly_fork_usage: Arc::new(Mutex::new(load_monthly_fork_usage(&path))),
            monthly_fork_usage_path: Some(path.clone()),
            ..OrgLimits::default()
        };
        rebooted
            .enforce_monthly_fork_budget(&org)
            .expect("3rd after restart")
            .consume();
        rebooted
            .enforce_monthly_fork_budget(&org)
            .expect_err("4th blocked after restart");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn monthly_fork_budget_refunds_on_drop_without_consume() {
        let limits = OrgLimits::with_max_forks_per_org_per_month(Some(2));
        let org = OrgId::new("acme");
        // Simulate two forks that fail after admission (tokens dropped
        // without consume). The budget should refund both.
        drop(limits.enforce_monthly_fork_budget(&org).expect("1st"));
        drop(limits.enforce_monthly_fork_budget(&org).expect("2nd"));
        // Cap is 2 but both were refunded, so two more must succeed.
        limits
            .enforce_monthly_fork_budget(&org)
            .expect("3rd")
            .consume();
        limits
            .enforce_monthly_fork_budget(&org)
            .expect("4th")
            .consume();
        // Now at 2/2 for real; the next call must be blocked.
        limits
            .enforce_monthly_fork_budget(&org)
            .expect_err("5th blocked");
    }

    #[test]
    fn seconds_until_next_utc_month_is_in_range() {
        // Known epoch seconds: 2027-01-15T12:00:00Z = 1800175200
        //   = 20833.5 days * 86400 = check with civil_from_days
        let (y, m, d) = crate::time::civil_from_days(20833);
        // Sanity: the anchor is somewhere in January 2027.
        assert_eq!((y, m, d), (2027, 1, 15));
        let now = 20833 * 86_400u64 + 43_200; // noon on day 20833
        let secs = seconds_until_next_utc_month(now);
        // January has 31 days; from the 15th at noon, next month
        // starts in 16.5 days = 1_425_600 seconds.
        assert_eq!(secs, 1_425_600);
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
