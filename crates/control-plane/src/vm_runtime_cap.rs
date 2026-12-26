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
//! **Reaper behaviour.** Every `NANOVM_REAP_INTERVAL_SECS` the
//! reaper scans the tracker and picks VMs older than the cap. What
//! happens next depends on `NANOVM_SNAPSHOT_BEFORE_REAP`:
//!
//! - Off (default): `Hypervisor::destroy` is called directly.
//!   Endpoint state is cleaned up the same way `destroy_vm` would.
//!   Customer loses any in-VM work.
//! - On: the reaper attempts a snapshot first through
//!   [`crate::AppState::snapshot_from_reaper`], which exercises
//!   the same code path a tenant's `POST /v1/vms/:id/snapshot`
//!   does (operation lock, hypervisor.snapshot, ownership record,
//!   recovery journal) minus the HTTP-side role/caller checks.
//!   Once the snapshot lands, the VM enters a grace window
//!   (`NANOVM_REAP_GRACE_SECS`, default 300 s) during which it
//!   keeps running — so a tenant observing the "about to be
//!   reaped" warn log has time to react before their work is
//!   torn down. When the window closes, destroy runs on the next
//!   reap tick.
//!
//! **Unverified on real KVM.** Snapshot-before-reap exercises the
//! snapshot path from the host rather than through a tenant RPC.
//! Snapshot-of-live-VMs-with-vsock landed in PR #392 as the
//! Firecracker-style TRANSPORT_RESET flow, but the laptop
//! acceptance checks in `docs/fork-entropy-design.md` and
//! `docs/vsock-snapshot-design.md` have not yet confirmed that
//! restore works end-to-end on real KVM. Keep
//! `NANOVM_SNAPSHOT_BEFORE_REAP` off in prod until those pass; the
//! default is off for exactly that reason.
//!
//! The 80%-warn + refuse-new-at-100% side of the coordinator's
//! defaults lives on the admission caps (`enforce_vm_cap`,
//! `enforce_monthly_fork_budget`): both refuse at 100% today.
//! The pre-warn at 80% is a follow-up — it needs per-tenant usage
//! telemetry, which is tracked with the metrics work, not here.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use vm_core::VmId;

/// Per-VM wall-clock-age tracker. Cheap to clone — shares one
/// `Arc<Mutex<..>>`.
///
/// Also carries the "grace window" state for the snapshot-before-
/// reap path: VMs that have been snapshotted and are now waiting
/// `NANOVM_REAP_GRACE_SECS` before destroy. Kept on this struct
/// so the reaper's expired + grace logic sees one view.
#[derive(Debug, Clone, Default)]
pub struct VmAgeTracker {
    inner: Arc<Mutex<HashMap<VmId, Instant>>>,
    grace: Arc<Mutex<HashMap<VmId, Instant>>>,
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
        if let Ok(mut g) = self.grace.lock() {
            g.remove(&vm);
        }
    }

    /// Mark `vm` as entered into the post-snapshot grace window
    /// at `now`. The next reap tick that observes
    /// `now() - entered >= grace` destroys the VM. Overwriting an
    /// existing entry is fine: it only ever pushes the destroy
    /// further out.
    pub fn enter_grace(&self, vm: VmId) {
        if let Ok(mut g) = self.grace.lock() {
            g.insert(vm, Instant::now());
        }
    }

    /// Whether `vm` has entered the grace window and that window
    /// has now closed.
    pub fn grace_elapsed(&self, vm: VmId, grace: Duration) -> bool {
        let Ok(g) = self.grace.lock() else {
            return false;
        };
        g.get(&vm)
            .map(|entered| Instant::now().duration_since(*entered) >= grace)
            .unwrap_or(false)
    }

    /// Whether `vm` has entered the grace window at all.
    pub fn in_grace(&self, vm: VmId) -> bool {
        let Ok(g) = self.grace.lock() else {
            return false;
        };
        g.contains_key(&vm)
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

/// Read whether the reaper should attempt a snapshot before
/// destroying an expired VM. Off (`false`) by default: the
/// snapshot-plus-grace path exercises the snapshot code
/// host-side rather than through a tenant RPC, and its restore
/// side has not yet been confirmed on real KVM — see the module
/// doc.
pub fn snapshot_before_reap_from_env() -> bool {
    matches!(
        std::env::var("NANOVM_SNAPSHOT_BEFORE_REAP")
            .ok()
            .as_deref()
            .map(str::trim),
        Some("1") | Some("true") | Some("yes") | Some("on")
    )
}

/// Read the post-snapshot grace window. Default 300 s. Same
/// panic-on-unparseable shape as the other knobs.
pub fn reap_grace_from_env() -> Duration {
    parse_env_secs("NANOVM_REAP_GRACE_SECS").unwrap_or_else(|| Duration::from_secs(300))
}

/// Snapshot-before-reap policy. `None` = slice-1 behaviour
/// (destroy immediately). `Some` enables the snapshot-plus-grace
/// path: the reaper calls `snapshot` on an expired VM; on success
/// the VM enters a grace window of `grace` before destroy; on
/// failure the reaper falls back to destroying immediately.
pub struct SnapshotBeforeReap {
    /// How long a VM stays alive after a successful snapshot
    /// before destroy fires on the next tick. Typical: 5 minutes,
    /// giving an observing tenant time to see the warn log and
    /// claim the snapshot.
    pub grace: Duration,
    /// Attempt a snapshot of the VM. `true` = snapshotted
    /// successfully, enter grace; `false` = snapshot failed,
    /// destroy this tick.
    pub snapshot: Arc<dyn Fn(VmId) -> bool + Send + Sync>,
}

impl std::fmt::Debug for SnapshotBeforeReap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SnapshotBeforeReap")
            .field("grace", &self.grace)
            .finish()
    }
}

/// Spawn the background reaper. Returns a [`tokio::task::JoinHandle`]
/// the caller can keep for graceful shutdown; dropping it is fine
/// too — the task will keep running until the runtime stops.
///
/// Does nothing (no task spawned) when the cap is `None`: an
/// unlimited deployment pays zero cost.
///
/// `destroy` is the per-VM reclamation closure. The default wiring
/// in `server.rs` passes `AppState::reap_vm`, which matches what
/// `DELETE /v1/vms/:id` does. `snapshot_policy`, when `Some`,
/// enables slice 2 (snapshot-before-stop + grace window).
pub fn spawn_reaper<F>(
    tracker: VmAgeTracker,
    cap: Option<Duration>,
    interval: Duration,
    destroy: F,
    snapshot_policy: Option<SnapshotBeforeReap>,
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
                match &snapshot_policy {
                    Some(policy) if tracker.in_grace(vm) => {
                        if tracker.grace_elapsed(vm, policy.grace) {
                            tracing::warn!(
                                vm = vm.0,
                                cap_secs = cap.as_secs(),
                                grace_secs = policy.grace.as_secs(),
                                "vm_runtime_cap: grace window elapsed, reaping VM"
                            );
                            destroy(vm);
                        }
                        // Still in grace: let the VM run.
                    }
                    Some(policy) => {
                        tracing::warn!(
                            vm = vm.0,
                            cap_secs = cap.as_secs(),
                            grace_secs = policy.grace.as_secs(),
                            "vm_runtime_cap: VM past cap, attempting snapshot before reap"
                        );
                        if (policy.snapshot)(vm) {
                            tracker.enter_grace(vm);
                        } else {
                            tracing::warn!(
                                vm = vm.0,
                                "vm_runtime_cap: pre-reap snapshot failed, destroying anyway"
                            );
                            destroy(vm);
                        }
                    }
                    None => {
                        tracing::warn!(
                            vm = vm.0,
                            cap_secs = cap.as_secs(),
                            "vm_runtime_cap: reaping VM past its wall-clock cap"
                        );
                        destroy(vm);
                    }
                }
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
