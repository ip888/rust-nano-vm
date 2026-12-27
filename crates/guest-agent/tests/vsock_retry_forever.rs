//! Regression guard (PR #432): the agent's vsock main loop must NOT
//! fall through to a terminal "park forever" after the initial
//! connect budget drains. If it did, an agent whose boot-time
//! connects all failed (because the host listener wasn't up yet or
//! the port was wrong) would be snapshotted in a parked state, and
//! the restored fork's `TRANSPORT_RESET` would have no reconnect
//! loop to deliver into — `post_fork_reseed` would then time out and
//! the engine's fail-closed seal would kill every fork of that
//! snapshot.
//!
//! This test is `/dev/kvm`-free — a source-regex check, same shape
//! as `crates/vm-kvm/tests/restore_binds_port_forwards_after_reseed.rs`
//! — so CI catches a regression even on a hosted runner.

#[test]
fn run_vsock_session_does_not_park_on_drained_budget() {
    let src = std::fs::read_to_string("src/main.rs").expect(
        "expected to run from crates/guest-agent; could not read src/main.rs",
    );

    // Find the body of `fn run_vsock_session` and slice to the next
    // top-level `fn ` at column zero, so a `park_forever` in a
    // different function cannot false-positive this test.
    let header = src
        .find("fn run_vsock_session(")
        .expect("could not find `fn run_vsock_session(` in guest-agent main.rs");
    let after_header = &src[header + 1..];
    let next_fn_rel = after_header
        .find("\nfn ")
        .expect("no `\\nfn ` after run_vsock_session — malformed source?");
    let window = &src[header..header + 1 + next_fn_rel];

    assert!(
        !window.contains("park_forever"),
        "run_vsock_session() calls `park_forever` — a parked agent \
         cannot answer post-fork reseed after a snapshot/restore. \
         Replace the terminal park with a retry loop."
    );
    assert!(
        window.contains("continue"),
        "run_vsock_session() does not `continue` on a drained budget \
         — the connect budget must retry, not fall through to the \
         end of the function (which would exit PID 1 and panic the \
         guest kernel)."
    );
}
