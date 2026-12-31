//! Regression guard: `restore()` must pulse the KVM IRQ line after
//! delivering `VIRTIO_VSOCK_EVENT_TRANSPORT_RESET` into the restored
//! guest's event queue. Without the pulse the guest's virtio-vsock
//! driver never sees the event-queue completion, `reset_sock` never
//! runs, the agent stays blocked in `read()` on its stale socket, and
//! `post_fork_reseed` waits 15 s for an `established_connection` that
//! never comes.
//!
//! The call was dropped once already, by GitHub's squash-merge of
//! PR #392 (the review follow-up commit that added it did not land
//! on main), which is exactly the kind of regression a source-level
//! check catches that an API-level unit test cannot: the device-layer
//! contract (`process()` returns `Ok(true)`, meaning "raise IRQ") is
//! still honoured by `virtio-vsock` after the squash; what was lost
//! was the vm-kvm orchestration that acts on that return value.
//!
//! Needing `/dev/kvm` to exercise the live KVM path would be a shame
//! here because CI does not have it; a cheap text-level assertion
//! keeps the regression closed without adding a KVM-only test.

use std::fs;
use std::path::PathBuf;

#[test]
fn restore_calls_pulse_irq_after_transport_reset_process() {
    let path: PathBuf = [env!("CARGO_MANIFEST_DIR"), "src", "lib.rs"]
        .iter()
        .collect();
    let src = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));

    let pending_idx = src.find("device.transport_reset_pending()").expect(
        "restore() must still gate its TRANSPORT_RESET delivery on \
         `device.transport_reset_pending()` — if you renamed the \
         guard, keep this test in sync",
    );

    // The pulse must live inside the same if-branch, so search only
    // forward from the gate and only within a small window (the block
    // is well under 2 KiB). A pulse somewhere else in the file does
    // not count.
    let window_end = (pending_idx + 2048).min(src.len());
    let window = &src[pending_idx..window_end];
    assert!(
        window.contains("backend.pulse_irq()"),
        "restore() no longer calls `backend.pulse_irq()` after \
         `device.process()` for a pending TRANSPORT_RESET. \
         The forked guest's virtio-vsock driver will not see the \
         event-queue completion, the agent will not reconnect, \
         and `post_fork_reseed` will time out."
    );

    // And the pulse must be inside the Ok(raised) branch — pulsing
    // on process error (or on a false-returning process) would be
    // both wrong and misleading. Require the string "if raised"
    // between the gate and the pulse call.
    let pulse_rel = window.find("backend.pulse_irq()").unwrap();
    let before_pulse = &window[..pulse_rel];
    assert!(
        before_pulse.contains("if raised"),
        "`backend.pulse_irq()` for TRANSPORT_RESET is no longer \
         gated on `process()` returning `Ok(true)`. Pulsing on a \
         failed or no-op process would mislead the guest driver."
    );
}
