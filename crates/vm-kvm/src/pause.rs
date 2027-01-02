//! Controller-owned pause and cancellation for a single vCPU.
use super::{vmstate, VmError, VmResult};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// Coordination channel between the hypervisor and a running vCPU thread.
///
/// `stop` and `pause` are polled by the loop; a kick signal (`SIGRTMIN`)
/// breaks the vCPU out of a blocking `KVM_RUN` so it notices a flag
/// promptly. On a pause request the thread captures its own [`vmstate::VcpuState`]
/// (only it owns the `VcpuFd`) into `slot`, signals `cvar`, and parks until
/// the controller takes the state and releases its pause guard.
#[derive(Debug, Default)]
pub(super) struct VcpuControl {
    pub(super) stop: AtomicBool,
    pub(super) pause: AtomicBool,
    slot: Mutex<PauseSlot>,
    cvar: Condvar,
    /// Diagnostics for the fail-closed restore path. `vm_entries`
    /// counts KVM_RUN entries; `last_exit_kind` is a small integer
    /// recording the most recent VcpuExit variant (see the match
    /// arms in `run_vcpu_loop`). Both are updated lock-free so a
    /// stalled vCPU does not stop the host reading them.
    pub(super) vm_entries: AtomicU64,
    pub(super) last_exit_kind: AtomicU32,
}

/// The pause hand-off slot guarded by [`VcpuControl::slot`].
#[derive(Debug, Default)]
struct PauseSlot {
    generation: u64,
    /// Set by the vCPU thread once parked: `Ok(state)` or `Err(msg)` if the
    /// capture ioctls failed. The controller `take()`s it.
    captured: Option<Result<vmstate::VcpuState, String>>,
}

/// Only the controller clears a pause. A failed kick, failed capture,
/// timeout or error while writing the image releases it on scope exit.
#[must_use]
pub(super) struct Pause<'a>(&'a VcpuControl);

fn poisoned<T>(_: std::sync::PoisonError<T>) -> VmError {
    VmError::Backend("vm-kvm: vcpu pause slot poisoned".into())
}

impl VcpuControl {
    fn lock(&self) -> VmResult<MutexGuard<'_, PauseSlot>> {
        self.slot.lock().map_err(poisoned)
    }

    pub(super) fn request_pause(&self) -> VmResult<Pause<'_>> {
        let mut slot = self.lock()?;
        if self.stop.load(Ordering::SeqCst) || self.pause.load(Ordering::SeqCst) {
            return Err(VmError::Backend("vCPU stopping or already paused".into()));
        }
        slot.generation = slot
            .generation
            .checked_add(1)
            .ok_or_else(|| VmError::Backend("vCPU pause generation exhausted".into()))?;
        self.pause.store(true, Ordering::SeqCst);
        Ok(Pause(self))
    }

    pub(super) fn request_stop(&self) {
        // Change the predicate under the waiter's lock even on teardown.
        // No captured state is consumed from a poisoned slot.
        let _slot = self
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.stop.store(true, Ordering::SeqCst);
        self.cvar.notify_all();
    }

    pub(super) fn capture_and_park(
        &self,
        capture: impl FnOnce() -> VmResult<vmstate::VcpuState>,
    ) -> VmResult<()> {
        let generation = {
            let slot = self.lock()?;
            if !self.pause.load(Ordering::SeqCst) || self.stop.load(Ordering::SeqCst) {
                return Ok(());
            }
            slot.generation
        };
        // Capture without the lock so the controller can time out. Discard
        // late results even if another pause has already been requested.
        let result = capture().map_err(|e| e.to_string());
        let mut slot = self.lock()?;
        if slot.generation != generation || !self.pause.load(Ordering::SeqCst) {
            return Ok(());
        }
        slot.captured = Some(result);
        self.cvar.notify_all();
        while slot.generation == generation
            && self.pause.load(Ordering::SeqCst)
            && !self.stop.load(Ordering::SeqCst)
        {
            slot = self.cvar.wait(slot).map_err(poisoned)?;
        }
        Ok(())
    }
}

impl Pause<'_> {
    pub(super) fn take_state(&self, timeout: Duration) -> VmResult<vmstate::VcpuState> {
        let control = self.0;
        let (mut slot, _) = control
            .cvar
            .wait_timeout_while(control.lock()?, timeout, |slot| {
                slot.captured.is_none() && !control.stop.load(Ordering::SeqCst)
            })
            .map_err(poisoned)?;
        if control.stop.load(Ordering::SeqCst) {
            return Err(VmError::Backend("vCPU stopped during pause".into()));
        }
        slot.captured
            .take()
            .ok_or_else(|| VmError::Backend("vm-kvm: timed out pausing vCPU".into()))?
            .map_err(VmError::Backend)
    }
}

impl Drop for Pause<'_> {
    fn drop(&mut self) {
        let mut slot = self
            .0
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        slot.captured = None;
        self.0.pause.store(false, Ordering::SeqCst);
        self.0.cvar.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn cancellation_during_capture_cannot_satisfy_next_pause() {
        let control = VcpuControl::default();
        let pause = control.request_pause().unwrap();
        let mut next = None;
        control
            .capture_and_park(|| {
                assert!(pause.take_state(Duration::ZERO).is_err());
                drop(pause);
                next = Some(control.request_pause().unwrap());
                Err(VmError::Backend("late".into()))
            })
            .unwrap();
        assert!(control.lock().unwrap().captured.is_none());
        assert!(control.pause.load(Ordering::SeqCst));
        drop(next);
        assert!(!control.pause.load(Ordering::SeqCst));
    }

    #[test]
    fn failed_capture_releases_worker_for_immediate_retry() {
        let control = VcpuControl::default();
        thread::scope(|s| {
            for i in 0..2 {
                let pause = control.request_pause().unwrap();
                assert!(control.request_pause().is_err());
                let c = &control;
                s.spawn(move || {
                    c.capture_and_park(|| Err(VmError::Backend(format!("fault {i}"))))
                        .unwrap()
                });
                let error = pause.take_state(Duration::from_secs(3)).unwrap_err();
                assert!(error.to_string().contains(&format!("fault {i}")));
                drop(pause);
            }
        });
        assert!(!control.pause.load(Ordering::SeqCst));
    }

    #[test]
    fn stop_wakes_parked_worker_with_guard_still_live() {
        let control = VcpuControl::default();
        let pause = control.request_pause().unwrap();
        thread::scope(|s| {
            let (tx, rx) = std::sync::mpsc::channel();
            let worker = &control;
            s.spawn(move || {
                worker
                    .capture_and_park(|| Err(VmError::Backend("fault".into())))
                    .unwrap();
                tx.send(()).unwrap();
            });
            assert!(pause
                .take_state(Duration::from_secs(3))
                .unwrap_err()
                .to_string()
                .contains("fault"));
            control.request_stop();
            let result = rx.recv_timeout(Duration::from_secs(3));
            drop(pause);
            result.unwrap();
        });
    }

    #[test]
    fn poisoned_slot_fails_closed_but_allows_teardown() {
        let control = VcpuControl::default();
        let pause = control.request_pause().unwrap();
        thread::scope(|s| {
            assert!(s
                .spawn(|| {
                    let _slot = control.lock().unwrap();
                    panic!("inject slot poison");
                })
                .join()
                .is_err());
        });
        assert!(pause.take_state(Duration::ZERO).is_err());
        drop(pause);
        assert!(control.request_pause().is_err());
        control.request_stop();
        assert!(control.stop.load(Ordering::SeqCst));
        assert!(!control.pause.load(Ordering::SeqCst));
    }
}
