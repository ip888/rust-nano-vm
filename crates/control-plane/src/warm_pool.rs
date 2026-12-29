//! Pre-warmed VM pool for snapshot forks.
//!
//! `POST /v1/snapshots/:id/fork` is the headline product op — on real KVM
//! a cold restore costs ~7-15 ms (memory map + vCPU setup). For
//! eval-style workloads that fan a single snapshot out to thousands of
//! children, we can hide that latency behind a background pool of
//! already-restored VMs and hand one out on each request, dropping the
//! customer-visible fork to sub-millisecond.
//!
//! Sizing:
//!
//! - `NANOVM_WARM_POOL_PER_SNAPSHOT` — target depth maintained per
//!   snapshot. Default `0` (disabled). Real workloads pick `4`-`16`.
//!
//! Lifecycle:
//!
//! - The pool warms lazily: the first miss against a snapshot kicks the
//!   first refill, so subsequent forks hit the warm path. (Pre-warming
//!   on snapshot creation would be cheaper for steady-state, but the
//!   first fork still tells us we *will* be forking — no allocations
//!   for snapshots no one is actively forking.)
//! - When the caller deletes a snapshot, [`WarmPool::drain`] destroys
//!   every pre-restored VM for that snapshot before the underlying
//!   `delete_snapshot` runs. Without this, the parent snapshot would
//!   vanish out from under the warm children.
//! - On process shutdown the OS reclaims everything. We deliberately
//!   don't run a synchronous drain on signal — graceful shutdown is
//!   already best-effort here, and a fast restart matters more than
//!   tidy queue accounting.
//!
//! Refill is bounded: each take inspects `(depth + in-flight)` against
//! `per_snapshot` and only spawns enough tasks to close the gap. Refill
//! failures (e.g. snapshot deleted out from under us) are logged at
//! `debug` and the in-flight counter is released; the next take retries.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use tracing::{debug, warn};
use vm_core::{Hypervisor, SnapshotId, VmHandle};

/// Default target depth per snapshot. `0` keeps the pool disabled — no
/// background tasks, every fork takes the cold path.
pub const DEFAULT_WARM_PER_SNAPSHOT: usize = 0;

/// Pre-warmed VM pool. Shared across handlers via `Arc<WarmPool>`.
pub struct WarmPool {
    hypervisor: Arc<dyn Hypervisor>,
    per_snapshot: usize,
    inner: Mutex<Inner>,
}

impl std::fmt::Debug for WarmPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WarmPool")
            .field("per_snapshot", &self.per_snapshot)
            .field("hypervisor", &"<dyn Hypervisor>")
            .finish()
    }
}

#[derive(Debug, Default)]
struct Inner {
    queues: HashMap<SnapshotId, Queue>,
}

#[derive(Debug, Default)]
struct Queue {
    ready: VecDeque<VmHandle>,
    pending: usize,
    // An ID can be reused after drain, e.g. after a failed delete.
    generation: Arc<()>,
}

/// One reserved slot. Dropping a cancelled or panicking task releases its slot.
struct Refill {
    pool: Arc<WarmPool>,
    snap: SnapshotId,
    generation: Option<Arc<()>>,
}

impl Refill {
    fn finish(&mut self, handle: Option<VmHandle>) {
        let Some(generation) = self.generation.take() else {
            return;
        };
        if let Ok(mut inner) = self.pool.inner.lock() {
            if let Some(queue) = inner
                .queues
                .get_mut(&self.snap)
                .filter(|q| Arc::ptr_eq(&generation, &q.generation))
            {
                // Publish and release in one critical section. No take can
                // reserve this slot between decrementing and enqueueing.
                queue.pending -= 1;
                if let Some(h) = handle {
                    let vm = h.id;
                    queue.ready.push_back(h);
                    drop(inner);
                    debug!("warm slot published snapshot={} vm={}", self.snap.0, vm.0);
                } else if queue.pending == 0 && queue.ready.is_empty() {
                    inner.queues.remove(&self.snap);
                }
                return;
            }
        }
        // Drained during restore. Never destroy a VM under the queue lock.
        if let Some(h) = handle {
            self.pool.reap(self.snap, h);
        }
    }
}

impl Drop for Refill {
    fn drop(&mut self) {
        self.finish(None);
    }
}

impl WarmPool {
    /// Construct a pool that maintains `per_snapshot` pre-restored VMs
    /// per source snapshot. `per_snapshot == 0` returns a disabled pool
    /// that always misses.
    pub fn new(hypervisor: Arc<dyn Hypervisor>, per_snapshot: usize) -> Arc<Self> {
        Arc::new(Self {
            hypervisor,
            per_snapshot,
            inner: Mutex::new(Inner::default()),
        })
    }

    /// Convenience: a disabled pool. Equivalent to `new(hv, 0)`. Used
    /// as the default in `AppState`.
    pub fn disabled(hypervisor: Arc<dyn Hypervisor>) -> Arc<Self> {
        Self::new(hypervisor, 0)
    }

    /// Build from env (`NANOVM_WARM_POOL_PER_SNAPSHOT`), falling back
    /// to [`DEFAULT_WARM_PER_SNAPSHOT`] on parse failure.
    pub fn from_env(hypervisor: Arc<dyn Hypervisor>) -> Arc<Self> {
        let n = std::env::var("NANOVM_WARM_POOL_PER_SNAPSHOT")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(DEFAULT_WARM_PER_SNAPSHOT);
        Self::new(hypervisor, n)
    }

    /// `true` when the pool is disabled (target depth = 0).
    pub fn is_disabled(&self) -> bool {
        self.per_snapshot == 0
    }

    /// Target depth maintained per snapshot.
    pub fn per_snapshot(&self) -> usize {
        self.per_snapshot
    }

    /// Pop a pre-warmed VM for `snap`. `None` means either the pool is
    /// disabled, the snapshot has no warm entries yet, or the queue
    /// drained faster than refill could keep up. Whether or not the
    /// take hit, the call also kicks a refill toward `per_snapshot`.
    pub fn take(self: &Arc<Self>, snap: SnapshotId) -> Option<VmHandle> {
        if self.is_disabled() {
            return None;
        }
        let (handle, needed, generation) = {
            let mut inner = self.inner.lock().ok()?;
            let queue = inner.queues.entry(snap).or_default();
            let handle = queue.ready.pop_front();
            let needed = self
                .per_snapshot
                .saturating_sub(queue.ready.len() + queue.pending);
            queue.pending += needed;
            (handle, needed, Arc::clone(&queue.generation))
        };
        for _ in 0..needed {
            let mut refill = Refill {
                pool: Arc::clone(self),
                snap,
                generation: Some(Arc::clone(&generation)),
            };
            // Complete on the blocking worker itself so cancelling an async
            // waiter cannot discard an already restored VM.
            tokio::task::spawn_blocking(move || match refill.pool.hypervisor.restore(snap) {
                Ok(h) => refill.finish(Some(h)),
                Err(e) => debug!(snap = snap.0, error = %e, "warm-pool refill failed"),
            });
        }
        handle
    }

    fn reap(&self, snap: SnapshotId, h: VmHandle) {
        if let Err(e) = self.hypervisor.destroy(h.id) {
            warn!(snap = snap.0, vm = h.id.0, error = %e, "warm-pool destroy failed");
        }
    }

    /// Destroy every pre-warmed VM for `snap` and forget the queue.
    /// Idempotent — calling for an unknown snapshot is a no-op. Call
    /// before the underlying `Hypervisor::delete_snapshot` so warm
    /// children are reaped before their parent disappears. A restore already
    /// running is reaped by its worker on completion, without blocking drain.
    pub fn drain(&self, snap: SnapshotId) {
        let queue = {
            let Ok(mut inner) = self.inner.lock() else {
                return;
            };
            inner.queues.remove(&snap)
        };
        if let Some(queue) = queue {
            for h in queue.ready {
                self.reap(snap, h);
            }
        }
    }

    /// Current ready-to-hand-out depth for `snap`. Observability /
    /// test helper; not used on the hot path.
    pub fn depth(&self, snap: SnapshotId) -> usize {
        self.inner
            .lock()
            .ok()
            .and_then(|i| i.queues.get(&snap).map(|q| q.ready.len()))
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use vm_core::VmConfig;
    use vm_mock::MockHypervisor;

    /// Spin until `cond` returns `true` or `timeout` elapses.
    async fn wait_until<F: FnMut() -> bool>(mut cond: F, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        while tokio::time::Instant::now() < deadline {
            if cond() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        cond()
    }

    fn fresh_snapshot(hv: &dyn Hypervisor) -> SnapshotId {
        let h = hv.create_vm(&VmConfig::default()).unwrap();
        hv.start(h.id).unwrap();
        hv.snapshot(h.id).unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn disabled_pool_always_misses() {
        let hv: Arc<dyn Hypervisor> = Arc::new(MockHypervisor::new());
        let snap = fresh_snapshot(&*hv);
        let pool = WarmPool::disabled(Arc::clone(&hv));
        assert!(pool.is_disabled());
        for _ in 0..5 {
            assert!(pool.take(snap).is_none());
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn first_take_misses_then_pool_warms() {
        let hv: Arc<dyn Hypervisor> = Arc::new(MockHypervisor::new());
        let snap = fresh_snapshot(&*hv);
        let pool = WarmPool::new(Arc::clone(&hv), 2);

        // Cold: queue empty, take returns None, refill kicks.
        assert!(pool.take(snap).is_none());

        // Refill should drive depth toward target (= 2).
        let warmed = wait_until(|| pool.depth(snap) == 2, Duration::from_secs(1)).await;
        assert!(warmed, "pool didn't reach target depth in time");

        // Hot: two takes should hit.
        assert!(pool.take(snap).is_some());
        assert!(pool.take(snap).is_some());

        // Each take re-kicks refill; the queue should return to depth.
        let refilled = wait_until(|| pool.depth(snap) == 2, Duration::from_secs(1)).await;
        assert!(refilled, "pool didn't refill after takes");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn drain_destroys_warm_children_and_zeroes_depth() {
        let hv: Arc<dyn Hypervisor> = Arc::new(MockHypervisor::new());
        let snap = fresh_snapshot(&*hv);
        let pool = WarmPool::new(Arc::clone(&hv), 3);

        // Prime the pool.
        let _ = pool.take(snap);
        wait_until(|| pool.depth(snap) == 3, Duration::from_secs(1)).await;

        let pre = hv.list_vms().unwrap().len();
        assert!(pre >= 3, "expected at least the warm children + base VM");

        pool.drain(snap);
        assert_eq!(pool.depth(snap), 0);

        let post = hv.list_vms().unwrap().len();
        assert!(
            post + 3 <= pre,
            "drain didn't destroy warm children: pre={pre} post={post}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn refill_concurrency_is_bounded_by_target_depth() {
        let hv: Arc<dyn Hypervisor> = Arc::new(MockHypervisor::new());
        let snap = fresh_snapshot(&*hv);
        let pool = WarmPool::new(Arc::clone(&hv), 4);

        // Fire many takes in quick succession. Even though every take
        // kicks refill, the (depth + in-flight) accounting must keep
        // total restores bounded to (takes + target).
        for _ in 0..16 {
            let _ = pool.take(snap);
        }
        // Let the system quiesce.
        wait_until(|| pool.depth(snap) == 4, Duration::from_secs(2)).await;
        assert_eq!(pool.depth(snap), 4);
    }

    #[tokio::test]
    async fn drain_invalidates_pending_restores_even_if_the_snapshot_survives() {
        let hv: Arc<dyn Hypervisor> = Arc::new(MockHypervisor::new());
        let snap = fresh_snapshot(&*hv);
        let pool = WarmPool::new(Arc::clone(&hv), 2);
        let before = hv.list_vms().unwrap().len();
        assert!(pool.take(snap).is_none());
        pool.drain(snap);
        // Simulate a failed backend delete. Even a successful late restore
        // must never repopulate the drained queue or leak a VM.
        assert!(wait_until(|| Arc::strong_count(&pool) == 1, Duration::from_secs(2)).await);
        assert_eq!(pool.depth(snap), 0);
        assert_eq!(hv.list_vms().unwrap().len(), before);
    }

    #[test]
    fn late_result_cannot_consume_a_new_reservation() {
        let hv: Arc<dyn Hypervisor> = Arc::new(MockHypervisor::new());
        let snap = fresh_snapshot(&*hv);
        let pool = WarmPool::new(Arc::clone(&hv), 1);
        let reserve = || {
            let mut inner = pool.inner.lock().unwrap();
            let queue = inner.queues.entry(snap).or_default();
            queue.pending += 1;
            Refill {
                pool: Arc::clone(&pool),
                snap,
                generation: Some(Arc::clone(&queue.generation)),
            }
        };

        let before = hv.list_vms().unwrap().len();
        let mut old = reserve();
        let stale = hv.restore(snap).unwrap();
        pool.drain(snap);
        let replacement = reserve();
        old.finish(Some(stale));
        assert_eq!(hv.list_vms().unwrap().len(), before);
        assert_eq!(pool.depth(snap), 0);
        assert_eq!(pool.inner.lock().unwrap().queues[&snap].pending, 1);
        drop(replacement); // cancellation must release this reservation
        assert!(!pool.inner.lock().unwrap().queues.contains_key(&snap));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn delete_while_refilling_leaves_no_children() {
        let hv: Arc<dyn Hypervisor> = Arc::new(MockHypervisor::new());
        let snap = fresh_snapshot(&*hv);
        let pool = WarmPool::new(Arc::clone(&hv), 2);
        let before = hv.list_vms().unwrap().len();
        assert!(pool.take(snap).is_none());
        pool.drain(snap);
        hv.delete_snapshot(snap).unwrap();
        assert!(wait_until(|| Arc::strong_count(&pool) == 1, Duration::from_secs(2)).await);
        assert_eq!(pool.depth(snap), 0);
        assert_eq!(hv.list_vms().unwrap().len(), before);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn refill_against_deleted_snapshot_does_not_panic() {
        let hv: Arc<dyn Hypervisor> = Arc::new(MockHypervisor::new());
        let snap = fresh_snapshot(&*hv);
        let pool = WarmPool::new(Arc::clone(&hv), 2);

        // An already deleted snapshot must release every reservation.
        // Deleting concurrently without drain can legitimately race a
        // successful restore. The test above covers invalidating those.
        hv.delete_snapshot(snap).unwrap();
        assert!(pool.take(snap).is_none());
        assert!(wait_until(|| Arc::strong_count(&pool) == 1, Duration::from_secs(2)).await);
        assert!(!pool.inner.lock().unwrap().queues.contains_key(&snap));
        assert_eq!(pool.depth(snap), 0);
    }
}
