//! Regression guard: `restore()` must bind port-forward host
//! listeners **after** `post_fork_reseed` has succeeded (or has been
//! explicitly opted out of). Binding them earlier is a security
//! regression: a tenant service in the fork would become externally
//! reachable before `/dev/urandom` has been re-seeded, opening a
//! window where a TLS handshake or token endpoint could answer with
//! keys derived from a stale CRNG.
//!
//! This was the second of three review follow-ups from PR #392 that
//! GitHub's squash-merge dropped (the first was the TRANSPORT_RESET
//! IRQ pulse, guarded by `restore_pulses_transport_reset_irq.rs`).
//! It has been re-applied on branch
//! `fix/vmgenid-fork-agent-timeout-diag`, and this test keeps it
//! closed at the source level — `/dev/kvm`-free so CI picks a
//! regression up.

use std::fs;
use std::path::PathBuf;

#[test]
fn restore_calls_build_port_proxies_after_post_fork_reseed() {
    let path: PathBuf = [env!("CARGO_MANIFEST_DIR"), "src", "lib.rs"]
        .iter()
        .collect();
    let src = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));

    // Find the restore() function. We scope the search to it so that
    // a build_port_proxies call on the create_vm path (which is also
    // fine) doesn't accidentally satisfy the assertion.
    let restore_hdr = src
        .find("fn restore(&self, snap: SnapshotId)")
        .or_else(|| src.find("fn restore(&self,"))
        .expect(
            "could not find `fn restore(` in vm-kvm/src/lib.rs — \
             if you renamed the method, keep this test in sync",
        );
    // The function body fits well under 32 KiB; cap the window.
    let window_end = (restore_hdr + 32_768).min(src.len());
    let window = &src[restore_hdr..window_end];

    let reseed_rel = window.find("post_fork_reseed").expect(
        "restore() no longer calls `post_fork_reseed` — the fork \
         entropy seal is gone, or has been renamed. Either way, \
         keep this regression guard in sync.",
    );
    let proxies_rel = window.find("build_port_proxies(").expect(
        "restore() no longer calls `build_port_proxies(` — if you \
         moved port-forward binding out of restore(), keep this test \
         in sync.",
    );
    assert!(
        proxies_rel > reseed_rel,
        "restore() calls `build_port_proxies(` BEFORE \
         `post_fork_reseed(` — a forked tenant service would become \
         externally reachable before its /dev/urandom is re-seeded. \
         Move the port-forward bind back below the seal (see \
         PR #392 review follow-up)."
    );
}
