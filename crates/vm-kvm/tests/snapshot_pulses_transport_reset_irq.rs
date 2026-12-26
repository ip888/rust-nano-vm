//! Regression guard: `snapshot()` must pulse the KVM IRQ line on the
//! **source** VM after `drop_live_connections` sets the vsock's
//! pending TRANSPORT_RESET flag. Without this, the source agent stays
//! blocked in `read()` on its stale vsock socket, nothing wakes it,
//! and the source appears silent on serial after the snapshot — the
//! same failure mode the fork had on main before PR #392's follow-up
//! was re-applied (see `restore_pulses_transport_reset_irq.rs`).
//!
//! `/dev/kvm`-free text-level check so CI catches a regression even
//! without the real-KVM acceptance test.

use std::fs;
use std::path::PathBuf;

#[test]
fn snapshot_calls_pulse_irq_after_drop_live_connections() {
    let path: PathBuf = [env!("CARGO_MANIFEST_DIR"), "src", "lib.rs"]
        .iter()
        .collect();
    let src = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));

    // Scope the search to the body of `fn snapshot(`.
    let start = src.find("fn snapshot(&self, id: VmId)").expect(
        "could not find `fn snapshot(&self, id: VmId)` in vm-kvm/src/lib.rs — \
         if you renamed the method, keep this test in sync",
    );
    let window_end = (start + 32_768).min(src.len());
    let window = &src[start..window_end];

    let drop_rel = window.find("device.drop_live_connections()").expect(
        "snapshot() no longer calls `device.drop_live_connections()` — \
         if you renamed the Firecracker-style transport-reset slice, \
         keep this test in sync",
    );
    let after_drop = &window[drop_rel..];

    assert!(
        after_drop.contains("backend.pulse_irq()"),
        "snapshot() no longer calls `backend.pulse_irq()` after \
         `drop_live_connections()`. The source agent will not see \
         its vsock reset interrupt, will stay blocked in read(), \
         and the source VM will appear silent on serial after the \
         snapshot. Restore this call on the source path."
    );
    // And it must be gated on the pending flag — pulsing on a device
    // that never set `pending_transport_reset` would be a no-op in
    // the best case and wrong in the worst. Require the gate string
    // between `drop_live_connections` and the pulse.
    let pulse_pos = after_drop.find("backend.pulse_irq()").unwrap();
    assert!(
        after_drop[..pulse_pos].contains("transport_reset_pending()"),
        "the source-side `backend.pulse_irq()` is no longer gated on \
         `device.transport_reset_pending()`. Re-gate it so the pulse \
         only happens when `drop_live_connections` actually set the \
         flag (e.g. when the snapshot carried vsock state)."
    );
}
