//! Per-VM wall-clock runtime cap with a background reaper.
//!
//! This is the admission-side spend cap on the time axis: a tenant
//! VM that has been running longer than
//! `NANOVM_MAX_VM_RUNTIME_SECS` is reclaimed by a background reaper.
//! Pairs with:
//!
//! - `NANOVM_MAX_VMS_PER_ORG` — concurrency cap (count axis)
//! - `NANOVM_MAX_SNAPSHOTS_PER_ORG` + `NANOVM_MAX_BYTES_PER_ORG` —
//!   snapshot storage caps (count + byte axes)
//! - `NANOVM_MAX_FORKS_PER_ORG_PER_MONTH` — spend cap on starts
//!
//! ## Design
//!
//! **Where the start time lives.** We don't want to touch the
//! `OwnershipStore` trait or its persistent backends just for this,
//! so VM start times live in a separate in-memory `VmAgeTracker`.
//! A control-plane restart loses the start times, which means the
//! reaper's clock resets — but on restart the hypervisor re-adopts
//! live VMs through the recovery journal, and those adopted VMs
//! will be re-observed by the next reaper pass with a fresh start
//! time. Persistence can come later with the billing store.
//!
//! **Reaper behaviour (slice 1, this change).** Every
//! `NANOVM_REAP_INTERVAL_SECS` the reaper scans the tracker, picks
//! VMs older than the cap, and calls `Hypervisor::destroy` on each
//! one. Ownership rows and endpoint state are cleaned up the same
//! way `destroy_vm` would.
//!
//! **Slice 2 (follow-up).** Snapshot-before-stop with a configurable
//! grace period (coordinator's recommended defaults: warn at 80%,
//! refuse new at 100%, snapshot then stop, never delete snapshots
//! because of a cap). That needs a per-VM "last snapshot ok?" flag
//! and a grace-period scheduler, so it ships separately.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use vm_core::VmId;

/// Per-VM wall-clock-age tracker. Cheap to clone — shares one
/// `Arc<Mutex<..>>`.
#[derive(Debug, Clone, Default)]
pub struct VmAgeTracker {
    inner: Arc<Mutex<HashMap<VmId, Instant>>>,
}

impl VmAgeTracker {
    /// Record that `vm` just started. Overwrites any prior entry so
    /// an adopted-on-recovery VM gets its clock reset the first
    /// time the reaper observes it.
    pub fn record(&self, vm: VmId) {
        if let Ok(mut map) = self.inner.lock() {
            map.insert(vm, Instant::now());
        }
    }

    /// Forget `vm` — the VM was destroyed or the recovery journal
    /// marked it gone. Idempotent.
    pub fn forget(&self, vm: VmId) {
        if let Ok(mut map) = self.inner.lock() {
            map.remove(&vm);
        }
    }

    /// Return every VM whose wall-clock age is at or past `cap`.
    /// Called by the reaper; the caller then decides what to do
    /// (destroy for slice 1, snapshot-then-destroy for slice 2).
    pub fn expired(&self, cap: Duration) -> Vec<VmId> {
        let Ok(map) = self.inner.lock() else {
            return Vec::new();
        };
        let now = Instant::now();
        map.iter()
            .filter_map(|(vm, started)| (now.duration_since(*started) >= cap).then_some(*vm))
            .collect()
    }

    /// Introspection for tests.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.inner.lock().map(|g| g.len()).unwrap_or(0)
    }
}

/// Read the configured runtime cap from the environment.
///
/// - Unset / empty / `0` → `None` (unlimited; the reaper does
///   nothing).
/// - Positive integer → `Some(Duration::from_secs(n))`.
/// - Unparseable → **panic** at startup. Same fail-closed shape as
///   the other admission caps.
pub fn runtime_cap_from_env() -> Option<Duration> {
    parse_env_secs("NANOVM_MAX_VM_RUNTIME_SECS")
}

/// Read the reaper tick interval. Default 60 s when unset; tests
/// can override. Same panic-on-unparseable shape.
pub fn reaper_interval_from_env() -> Duration {
    parse_env_secs("NANOVM_REAP_INTERVAL_SECS").unwrap_or_else(|| Duration::from_secs(60))
}

/// Spawn the background reaper. Returns a [`tokio::task::JoinHandle`]
/// the caller can keep for graceful shutdown; dropping it is fine
/// too — the task will keep running until the runtime stops.
///
/// Does nothing (no task spawned) when the cap is `None`: an
/// unlimited deployment pays zero cost.
///
/// `destroy` is the per-VM reclamation closure. The default wiring
/// in `server.rs` passes the hypervisor's `destroy` plus the state's
/// `forget_endpoint_state`, which matches what `DELETE /v1/vms/:id`
/// does. Slice 2 (snapshot-before-stop with grace period) replaces
/// this closure; the tracker and the interval stay the same.
pub fn spawn_reaper<F>(
    tracker: VmAgeTracker,
    cap: Option<Duration>,
    interval: Duration,
    destroy: F,
) -> Option<tokio::task::JoinHandle<()>>
where
    F: Fn(VmId) + Send + Sync + 'static,
{
    let cap = cap?;
    let destroy = Arc::new(destroy);
    Some(tokio::spawn(async move {
        let mut tick = tokio::time::interval(interval);
        // The first tick fires immediately; skip it so the reaper
        // doesn't race VM-creation calls that just landed.
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await;
        loop {
            tick.tick().await;
            let expired = tracker.expired(cap);
            if expired.is_empty() {
                continue;
            }
            for vm in expired {
                tracing::warn!(
                    vm = vm.0,
                    cap_secs = cap.as_secs(),
                    "vm_runtime_cap: reaping VM past its wall-clock cap"
                );
                destroy(vm);
            }
        }
    }))
}

fn parse_env_secs(name: &str) -> Option<Duration> {
    match std::env::var(name) {
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            panic!("{name} is set but is not valid UTF-8; refusing to start")
        }
        Ok(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            match trimmed.parse::<u64>() {
                Ok(0) => None,
                Ok(n) => Some(Duration::from_secs(n)),
                Err(e) => panic!(
                    "{name}={raw:?} could not be parsed as a non-negative integer: {e}; \
                     refusing to start (fail-closed on operator typo)"
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracker_records_and_forgets() {
        let t = VmAgeTracker::default();
        t.record(VmId(1));
        t.record(VmId(2));
        assert_eq!(t.len(), 2);
        t.forget(VmId(1));
        assert_eq!(t.len(), 1);
        t.forget(VmId(999)); // idempotent
        assert_eq!(t.len(), 1);
    }

    #[test]
    fn expired_returns_vms_past_cap() {
        let t = VmAgeTracker::default();
        t.record(VmId(1));
        // Any positive cap is instantly satisfied by a zero cap;
        // duration-from-zero is always >= zero. Use that rather
        // than sleep to keep the test deterministic.
        let expired = t.expired(Duration::from_secs(0));
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0], VmId(1));
    }

    #[test]
    fn expired_excludes_fresh_vms() {
        let t = VmAgeTracker::default();
        t.record(VmId(1));
        let expired = t.expired(Duration::from_secs(3600));
        assert!(expired.is_empty());
    }
}
