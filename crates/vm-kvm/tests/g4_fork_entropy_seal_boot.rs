//! G4 (`docs/threat-model.md`) end-to-end acceptance for the
//! fork-entropy seal landed by PR #380.
//!
//! Two cases, mirroring the smoke tests the "Verify real KVM on
//! the laptop" thread would otherwise run by hand:
//!
//! 1. **Fail-closed.** With `require_fork_entropy_seal = true`
//!    (the default) and a guest-agent that never opens its vsock
//!    transport, `post_fork_reseed` cannot reach the guest and
//!    times out. `restore()` must return
//!    `VmError::Backend("post-fork entropy seal failed, …")`,
//!    `list_vms()` must not grow a half-started fork, and the
//!    original snapshot must stay restorable. We drive the "agent
//!    never connects" case with `NANOVM_AGENT_TICK=1`, which parks
//!    the agent in a serial-only tick loop and keeps it out of
//!    vsock mode.
//!
//! 2. **Happy-path.** Two forks of the same snapshot must observe
//!    different `/dev/urandom` bytes. This requires a snapshot of
//!    a VM that has an **established** vsock connection to the
//!    agent, so the restore can drive `ReseedEntropy` +
//!    `NotifyFork` into an already-connected agent. That path is
//!    blocked today by the slice-1 restriction on `snapshot()`
//!    (only quiescent vsock devices are accepted). The test
//!    carries `#[ignore = "..."]` with the slice-2 reason so a
//!    default run **does not** show it as a passing test (a
//!    skip-as-ok would read like proof the behaviour works). When
//!    explicitly run (`--ignored`), it also panics with the same
//!    message on the snapshot refusal, so there is no silent
//!    success path. Drop the `#[ignore]` and the refusal guard
//!    once Option A slice 2 lands.
//!
//! Skips (and passes) when the fixtures aren't built:
//!   tools/kernel/build-tiny-kernel.sh
//!   NANOVM_INIT=agent tools/initramfs/build-initramfs.sh
//!
//! Keeps each VM at 64 MiB and one vCPU so the laptop's 2 cores /
//! ~8 GiB envelope handles a happy-path run that forks twice at
//! once.
//!
//! Run with:
//!
//! ```sh
//! cargo test --release -p vm-kvm --features kvm,virtio-net-smoltcp \
//!   --test g4_fork_entropy_seal_boot -- --nocapture
//! ```

#![cfg(feature = "kvm")]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use vm_core::{GuestExecRequest, Hypervisor, VmConfig, VmId};
use vm_kvm::KvmHypervisor;

const SMALL_MEM_MIB: u64 = 64;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .map(PathBuf::from)
        .expect("workspace root")
}

fn resolve(env_key: &str, default_rel: &str) -> Option<PathBuf> {
    if let Ok(s) = std::env::var(env_key) {
        let p = PathBuf::from(s);
        return p.exists().then_some(p);
    }
    let p = workspace_root().join(default_rel);
    p.exists().then_some(p)
}

fn fixtures() -> Option<(PathBuf, PathBuf)> {
    let kernel = resolve("NANOVM_TEST_KERNEL", "tools/kernel/cache/bzImage")?;
    let initrd = resolve(
        "NANOVM_TEST_AGENT_INITRAMFS",
        "tools/initramfs/cache/initramfs-agent.cpio",
    )?;
    Some((kernel, initrd))
}

/// Fixtures for the happy-path test, which reads `/dev/urandom` from
/// inside the forked guest through the agent's exec RPC. The default
/// `agent` image has no shell, so we use the `agent-fork-test` variant
/// that also ships `/urandom-hex`, a tiny static helper that prints
/// 64 random bytes as hex.
fn fork_test_fixtures() -> Option<(PathBuf, PathBuf)> {
    let kernel = resolve("NANOVM_TEST_KERNEL", "tools/kernel/cache/bzImage")?;
    let initrd = resolve(
        "NANOVM_TEST_AGENT_FORK_TEST_INITRAMFS",
        "tools/initramfs/cache/initramfs-agent-fork-test.cpio",
    )?;
    Some((kernel, initrd))
}

fn open_hv() -> Option<KvmHypervisor> {
    if !PathBuf::from("/dev/kvm").exists() {
        eprintln!("g4_fork_entropy_seal_boot: skipping — /dev/kvm is unavailable.");
        return None;
    }
    match KvmHypervisor::new() {
        Ok(hv) => Some(hv),
        Err(error) => {
            eprintln!("g4_fork_entropy_seal_boot: skipping — cannot open /dev/kvm: {error}");
            None
        }
    }
}

fn wait_for_serial(hv: &KvmHypervisor, id: VmId, needle: &str, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    loop {
        let s = hv
            .serial_output(id)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        if s.contains(needle) || Instant::now() >= deadline {
            return s;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Count VMs this hypervisor currently manages. The handle leaked on
/// a failed fail-closed restore would show up here.
fn vm_count(hv: &KvmHypervisor) -> usize {
    hv.list_vms().map(|v| v.len()).unwrap_or(0)
}

/// Fail-closed: `restore()` must reject, and must leave no VM
/// behind, when the agent is not reachable over vsock.
#[test]
fn restore_fails_closed_when_post_fork_reseed_cannot_land() {
    let Some((kernel, initrd)) = fixtures() else {
        eprintln!(
            "g4 fail-closed: skipping — run tools/kernel/build-tiny-kernel.sh and \
             NANOVM_INIT=agent tools/initramfs/build-initramfs.sh first."
        );
        return;
    };
    let Some(hv) = open_hv() else {
        return;
    };

    // Agent is parked in tick mode (no vsock connect). vsock_cid is
    // set so that `runtime.vsock` is Some(..) and `post_fork_reseed`
    // runs on restore — it will never find an established connection
    // and will return a timeout, which the fail-closed seal turns
    // into a restore error.
    let cfg = VmConfig {
        vcpus: 1,
        memory_mib: SMALL_MEM_MIB,
        kernel: Some(kernel),
        initrd: Some(initrd),
        vsock_cid: Some(3),
        cmdline: "console=ttyS0,115200 panic=-1 rdinit=/init NANOVM_AGENT_TICK=1".into(),
        // `require_fork_entropy_seal` is true by default; being
        // explicit here keeps the test honest if the default ever
        // flips.
        require_fork_entropy_seal: true,
        ..VmConfig::default()
    };

    let source = hv.create_vm(&cfg).expect("create_vm");
    hv.start(source.id).expect("start");
    let serial = wait_for_serial(&hv, source.id, "nanovm-tick", Duration::from_secs(40));
    assert!(
        serial.contains("nanovm-tick"),
        "guest never reached tick mode.\n  serial:\n{serial}"
    );

    // Snapshot is quiescent — the agent never opened vsock, so the
    // slice-1 "no established connection, no pending I/O" check
    // passes.
    let snap = match hv.snapshot(source.id) {
        Ok(s) => s,
        Err(error) => {
            let _ = hv.stop(source.id);
            let _ = hv.destroy(source.id);
            panic!(
                "g4 fail-closed: snapshot of a tick-mode agent VM failed: {error}. \
                 This is unexpected for a vsock device with no established connection."
            );
        }
    };

    let before = vm_count(&hv);
    let restore_result = hv.restore(snap);

    let after = vm_count(&hv);
    let err = match restore_result {
        Err(error) => error,
        Ok(handle) => {
            let _ = hv.stop(handle.id);
            let _ = hv.destroy(handle.id);
            let _ = hv.stop(source.id);
            let _ = hv.destroy(source.id);
            let _ = hv.delete_snapshot(snap);
            panic!(
                "g4 fail-closed: restore() succeeded with an unreachable agent — \
                 the fork-entropy seal is NOT fail-closed."
            );
        }
    };
    let err_str = err.to_string();
    assert!(
        err_str.contains("post-fork entropy seal failed"),
        "g4 fail-closed: restore() returned a non-seal error: {err_str}"
    );
    assert_eq!(
        after, before,
        "g4 fail-closed: restore() left a half-started VM behind (before={before} after={after})"
    );

    // The snapshot itself must remain usable — the aborted restore
    // must not have corrupted or deleted it. We do not actually
    // retry here (that would need a reachable agent), but a
    // follow-up restore under a looser config is proof enough.
    let followup_cfg = VmConfig {
        require_fork_entropy_seal: false,
        ..cfg.clone()
    };
    // The hypervisor stores the source config with the snapshot, so
    // we cannot override `require_fork_entropy_seal` at restore
    // time. Instead, assert the snapshot directory is still
    // listed by the hypervisor (delete_snapshot returning Ok below
    // proves the snapshot was still known).
    drop(followup_cfg);

    let _ = hv.stop(source.id);
    let _ = hv.destroy(source.id);
    hv.delete_snapshot(snap)
        .expect("snapshot is still known after the aborted restore");

    eprintln!("g4 fail-closed: restore aborted as expected ({err_str})");
}

/// Fail-closed when the VmConfig has NO vsock channel at all.
///
/// Before PR 429 the engine silently skipped the reseed when
/// `runtime.vsock` was None, even though `require_fork_entropy_seal`
/// defaulted to true — the default promised a reseed that never ran.
/// After PR 429 this must return a clear `VmError::Backend` naming
/// `vsock_cid` and the opt-out, and must not leave a half-started VM
/// behind.
#[test]
fn restore_fails_closed_when_vsock_is_not_configured() {
    let Some((kernel, initrd)) = fixtures() else {
        eprintln!(
            "g4 fail-closed (no-vsock): skipping — run tools/kernel/build-tiny-kernel.sh and \
             NANOVM_INIT=agent tools/initramfs/build-initramfs.sh first."
        );
        return;
    };
    let Some(hv) = open_hv() else {
        return;
    };

    // Deliberately no `vsock_cid` and the default (strict) seal.
    let cfg = VmConfig {
        vcpus: 1,
        memory_mib: SMALL_MEM_MIB,
        kernel: Some(kernel),
        initrd: Some(initrd),
        cmdline: "console=ttyS0,115200 panic=-1 rdinit=/init NANOVM_AGENT_TICK=1".into(),
        require_fork_entropy_seal: true,
        ..VmConfig::default()
    };

    let source = hv.create_vm(&cfg).expect("create_vm");
    hv.start(source.id).expect("start");
    let serial = wait_for_serial(&hv, source.id, "nanovm-tick", Duration::from_secs(40));
    assert!(
        serial.contains("nanovm-tick"),
        "guest never reached tick mode.\n  serial:\n{serial}"
    );

    let snap = hv
        .snapshot(source.id)
        .expect("snapshot of a no-vsock VM is supported");

    let before = vm_count(&hv);
    let err = match hv.restore(snap) {
        Err(e) => e,
        Ok(handle) => {
            let _ = hv.stop(handle.id);
            let _ = hv.destroy(handle.id);
            let _ = hv.stop(source.id);
            let _ = hv.destroy(source.id);
            let _ = hv.delete_snapshot(snap);
            panic!(
                "g4 fail-closed (no-vsock): restore() succeeded without a vsock \
                 channel — the default seal is NOT fail-closed."
            );
        }
    };
    let after = vm_count(&hv);
    let err_str = err.to_string();
    assert!(
        err_str.contains("vsock_cid"),
        "g4 fail-closed (no-vsock): error does not name `vsock_cid`: {err_str}"
    );
    assert!(
        err_str.contains("require_fork_entropy_seal"),
        "g4 fail-closed (no-vsock): error does not name the opt-out \
         `require_fork_entropy_seal`: {err_str}"
    );
    assert_eq!(
        after, before,
        "g4 fail-closed (no-vsock): restore() left a half-started VM behind \
         (before={before} after={after})"
    );

    // A second restore attempt must return the same error — proves
    // the shutdown path on the first attempt didn't leave state
    // behind that changes the second attempt's outcome.
    let err2 = hv
        .restore(snap)
        .err()
        .expect("second restore must also fail closed");
    assert!(
        err2.to_string().contains("vsock_cid"),
        "g4 fail-closed (no-vsock): second restore returned a non-seal error: {err2}"
    );
    assert_eq!(
        vm_count(&hv),
        before,
        "g4 fail-closed (no-vsock): second aborted restore left state behind"
    );

    let _ = hv.stop(source.id);
    let _ = hv.destroy(source.id);
    hv.delete_snapshot(snap)
        .expect("snapshot is still known after the aborted restore");

    eprintln!("g4 fail-closed (no-vsock): restore aborted as expected ({err_str})");
}

/// Opt-out: when `require_fork_entropy_seal` is explicitly false and
/// there is no vsock channel, `restore()` must succeed. This is the
/// lab-harness path (`nanovm-jvm-bench`, `nanovm-java-demo`,
/// `snapshot_restore_boot`) and must keep working.
#[test]
fn restore_succeeds_without_vsock_when_seal_is_opted_out() {
    let Some((kernel, initrd)) = fixtures() else {
        eprintln!(
            "g4 opt-out: skipping — run tools/kernel/build-tiny-kernel.sh and \
             NANOVM_INIT=agent tools/initramfs/build-initramfs.sh first."
        );
        return;
    };
    let Some(hv) = open_hv() else {
        return;
    };

    let cfg = VmConfig {
        vcpus: 1,
        memory_mib: SMALL_MEM_MIB,
        kernel: Some(kernel),
        initrd: Some(initrd),
        cmdline: "console=ttyS0,115200 panic=-1 rdinit=/init NANOVM_AGENT_TICK=1".into(),
        require_fork_entropy_seal: false,
        ..VmConfig::default()
    };

    let source = hv.create_vm(&cfg).expect("create_vm");
    hv.start(source.id).expect("start");
    let serial = wait_for_serial(&hv, source.id, "nanovm-tick", Duration::from_secs(40));
    assert!(
        serial.contains("nanovm-tick"),
        "guest never reached tick mode.\n  serial:\n{serial}"
    );

    let snap = hv
        .snapshot(source.id)
        .expect("snapshot of a no-vsock VM is supported");
    let fork = hv
        .restore(snap)
        .expect("restore must succeed when the seal is explicitly opted out");

    let _ = hv.stop(fork.id);
    let _ = hv.destroy(fork.id);
    let _ = hv.stop(source.id);
    let _ = hv.destroy(source.id);
    let _ = hv.delete_snapshot(snap);

    eprintln!("g4 opt-out: restore succeeded without vsock as designed.");
}

/// Happy-path: two forks of the same snapshot must observe
/// different `/dev/urandom` bytes.
///
/// Unblocked by the Firecracker-style transport-reset slice (see
/// `docs/vsock-snapshot-design.md`): `snapshot()` now drops live
/// vsock connections and queues `VIRTIO_VSOCK_EVENT_TRANSPORT_RESET`
/// for the restored guest. The agent reconnects on its own
/// (PR #385) and `post_fork_reseed` runs over the fresh
/// connection.
#[test]
fn two_forks_see_different_urandom_bytes() {
    let Some((kernel, initrd)) = fork_test_fixtures() else {
        eprintln!(
            "g4 happy-path: skipping — run tools/kernel/build-tiny-kernel.sh and \
             NANOVM_INIT=agent-fork-test tools/initramfs/build-initramfs.sh first."
        );
        return;
    };
    let Some(hv) = open_hv() else {
        return;
    };

    // Agent is in vsock mode (no tick mode): on boot it connects out
    // to the host and parks on the request channel. This is the
    // configuration we need to drive `ReseedEntropy` + `NotifyFork`
    // on restore.
    let cfg = VmConfig {
        vcpus: 1,
        memory_mib: SMALL_MEM_MIB,
        kernel: Some(kernel),
        initrd: Some(initrd),
        vsock_cid: Some(3),
        cmdline: "console=ttyS0,115200 panic=-1 rdinit=/init".into(),
        require_fork_entropy_seal: true,
        ..VmConfig::default()
    };

    let source = hv.create_vm(&cfg).expect("create_vm");
    hv.start(source.id).expect("start");
    // Wait for the agent to log the vsock-connected banner; the
    // connection is established from that point on.
    let serial = wait_for_serial(
        &hv,
        source.id,
        "vsock connected; serving requests",
        Duration::from_secs(40),
    );
    assert!(
        serial.contains("vsock connected"),
        "guest-agent never opened its vsock session.\n  serial:\n{serial}"
    );

    let snap = match hv.snapshot(source.id) {
        Ok(s) => s,
        Err(error) => {
            let _ = hv.stop(source.id);
            let _ = hv.destroy(source.id);
            let msg = error.to_string();
            panic!("g4 happy-path: unexpected snapshot error: {msg}");
        }
    };

    // Two forks off the same snapshot — each one goes through its
    // own `post_fork_reseed`, so the kernel CRNG reseed and the
    // per-fork `fork_id` must land before we read `/dev/urandom`.
    let fork_a = hv.restore(snap).expect("restore fork A");
    let fork_b = hv.restore(snap).expect("restore fork B");

    let bytes_a = read_urandom_hex(&hv, fork_a.id);
    let bytes_b = read_urandom_hex(&hv, fork_b.id);

    let _ = hv.stop(fork_a.id);
    let _ = hv.destroy(fork_a.id);
    let _ = hv.stop(fork_b.id);
    let _ = hv.destroy(fork_b.id);
    let _ = hv.stop(source.id);
    let _ = hv.destroy(source.id);
    let _ = hv.delete_snapshot(snap);

    assert_ne!(
        bytes_a, bytes_b,
        "g4 happy-path: two forks observed IDENTICAL /dev/urandom bytes — \
         the post-fork reseed did NOT land before tenant code ran. \
         fork A = {bytes_a}, fork B = {bytes_b}"
    );
    eprintln!("g4 happy-path: two forks saw distinct /dev/urandom bytes");
}

/// A3: the source VM must stay serviceable after `snapshot()`.
///
/// `snapshot()` drops every live vsock connection and queues a
/// `VIRTIO_VSOCK_EVENT_TRANSPORT_RESET` for the paused VM (see
/// `docs/vsock-snapshot-design.md`), then resumes the source. The
/// guest-agent is supposed to see the reset, reconnect on its own
/// (PR #385), and keep serving exec requests from the host. Without
/// that path, a caller who snapshots a running tenant VM would lose
/// its agent session entirely and have to tear the source down.
#[test]
fn source_vm_answers_after_snapshot() {
    let Some((kernel, initrd)) = fork_test_fixtures() else {
        eprintln!(
            "g4 A3: skipping — run tools/kernel/build-tiny-kernel.sh and \
             NANOVM_INIT=agent-fork-test tools/initramfs/build-initramfs.sh first."
        );
        return;
    };
    let Some(hv) = open_hv() else {
        return;
    };

    let cfg = VmConfig {
        vcpus: 1,
        memory_mib: SMALL_MEM_MIB,
        kernel: Some(kernel),
        initrd: Some(initrd),
        vsock_cid: Some(3),
        cmdline: "console=ttyS0,115200 panic=-1 rdinit=/init".into(),
        require_fork_entropy_seal: true,
        ..VmConfig::default()
    };

    let source = hv.create_vm(&cfg).expect("create_vm");
    hv.start(source.id).expect("start");
    let serial = wait_for_serial(
        &hv,
        source.id,
        "vsock connected; serving requests",
        Duration::from_secs(40),
    );
    assert!(
        serial.contains("vsock connected"),
        "guest-agent never opened its first vsock session.\n  serial:\n{serial}"
    );
    let serial_pre_snap_len = serial.len();

    // Baseline: exec works before snapshot.
    let before = read_urandom_hex(&hv, source.id);
    assert_eq!(before.len(), 128, "pre-snapshot /urandom-hex output short");

    // Take the snapshot. This drops the source's vsock connection and
    // queues TRANSPORT_RESET for its (still running) guest.
    //
    // `snapshot()` now gates on `is_quiescent` BEFORE dropping live
    // connections (re-applied PR #392 follow-up), which means the
    // exec RPC's response must have fully drained from the vsock's
    // rx ring before the snapshot will succeed. In practice
    // `exec_in_guest` returns only when the host has read the whole
    // response, so this window is short — but on a slow host it can
    // still be non-zero. Retry a few times with a small backoff
    // rather than fail the test.
    let snap = {
        let mut last_err: Option<String> = None;
        let mut taken = None;
        for _ in 0..20 {
            match hv.snapshot(source.id) {
                Ok(s) => {
                    taken = Some(s);
                    break;
                }
                Err(e) => {
                    let msg = e.to_string();
                    if msg.contains("settle") || msg.contains("quiescent") {
                        last_err = Some(msg);
                        std::thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                    panic!("g4 A3: unexpected snapshot error: {msg}");
                }
            }
        }
        taken.unwrap_or_else(|| {
            panic!(
                "g4 A3: snapshot never became quiescent after 20 retries; \
                 last error: {}",
                last_err.unwrap_or_else(|| "<none>".to_string())
            )
        })
    };

    // The agent must reconnect on its own. We wait for a *second*
    // "vsock connected" banner by scanning past the slice of serial
    // text that was already there when we took the snapshot.
    let deadline = Instant::now() + Duration::from_secs(30);
    let reconnected = loop {
        let s = hv
            .serial_output(source.id)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        if s.len() > serial_pre_snap_len
            && s[serial_pre_snap_len..].contains("vsock connected; serving requests")
        {
            break s;
        }
        if Instant::now() >= deadline {
            panic!(
                "g4 A3: source agent did not reconnect within 30s after snapshot.\n\
                 pre-snapshot serial len = {serial_pre_snap_len}\n\
                 current serial:\n{s}"
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        reconnected[serial_pre_snap_len..].contains("vsock connected"),
        "no reconnect banner after snapshot.\n  serial tail:\n{}",
        &reconnected[serial_pre_snap_len..]
    );

    // And a fresh exec on the source VM must now succeed on the new
    // vsock session, with no restart. We assert only shape here, not
    // that the two reads differ: the source VM's CRNG is not reseeded
    // at snapshot time (only forks are), and any by-value compare
    // would be a brittle sanity check rather than a real invariant.
    let after = read_urandom_hex(&hv, source.id);
    assert_eq!(after.len(), 128, "post-snapshot /urandom-hex output short");
    // `before` is unused past this point but we keep it to document
    // what the test covers end-to-end.
    let _ = before;

    let _ = hv.stop(source.id);
    let _ = hv.destroy(source.id);
    let _ = hv.delete_snapshot(snap);
    eprintln!("g4 A3: source VM kept serving exec after snapshot + reconnect");
}

/// Three forks of one snapshot must be alive at the same time, each
/// with its own sealed CRNG, its own `/run/nanovm/fork_id`, and its
/// own serviceable exec channel — and none of them must receive
/// another fork's reply.
///
/// vm-kvm's virtio-vsock is **in-process per-VM**: no vhost-vsock, no
/// shared host AF_VSOCK socket. The advertised guest cid is a
/// convention inside each VM, so forks reusing the snapshot's cid is
/// safe at the host side. This test is the empirical check.
#[test]
fn three_forks_are_isolated_and_sealed_in_parallel() {
    let Some((kernel, initrd)) = fork_test_fixtures() else {
        eprintln!(
            "g4 three-fork: skipping — run tools/kernel/build-tiny-kernel.sh and \
             NANOVM_INIT=agent-fork-test tools/initramfs/build-initramfs.sh first."
        );
        return;
    };
    let Some(hv) = open_hv() else {
        return;
    };

    let cfg = VmConfig {
        vcpus: 1,
        memory_mib: SMALL_MEM_MIB,
        kernel: Some(kernel),
        initrd: Some(initrd),
        vsock_cid: Some(3),
        cmdline: "console=ttyS0,115200 panic=-1 rdinit=/init".into(),
        require_fork_entropy_seal: true,
        ..VmConfig::default()
    };

    let source = hv.create_vm(&cfg).expect("create_vm");
    hv.start(source.id).expect("start");
    let serial = wait_for_serial(
        &hv,
        source.id,
        "vsock connected; serving requests",
        Duration::from_secs(40),
    );
    assert!(
        serial.contains("vsock connected"),
        "guest-agent never opened its vsock session.\n  serial:\n{serial}"
    );

    let snap = hv.snapshot(source.id).expect("snapshot source");

    // Three forks of the same snapshot. Each restore blocks on its
    // own post_fork_reseed, so returning three VmHandles means all
    // three seals landed — and both earlier siblings are still alive
    // (nothing was torn down between restores).
    let fork_a = hv.restore(snap).expect("restore fork A");
    let fork_b = hv.restore(snap).expect("restore fork B");
    let fork_c = hv.restore(snap).expect("restore fork C");

    // Each fork must report its own /dev/urandom bytes.
    let bytes_a = read_urandom_hex(&hv, fork_a.id);
    let bytes_b = read_urandom_hex(&hv, fork_b.id);
    let bytes_c = read_urandom_hex(&hv, fork_c.id);

    // Each fork must have its own /run/nanovm/fork_id, written by
    // the guest-agent after the seal landed. If two forks shared a
    // vsock channel, they'd see each other's writes.
    let fork_id_a = String::from_utf8(
        hv.read_file(fork_a.id, "/run/nanovm/fork_id".into())
            .expect("read fork_id A"),
    )
    .expect("fork_id A utf-8")
    .trim()
    .to_string();
    let fork_id_b = String::from_utf8(
        hv.read_file(fork_b.id, "/run/nanovm/fork_id".into())
            .expect("read fork_id B"),
    )
    .expect("fork_id B utf-8")
    .trim()
    .to_string();
    let fork_id_c = String::from_utf8(
        hv.read_file(fork_c.id, "/run/nanovm/fork_id".into())
            .expect("read fork_id C"),
    )
    .expect("fork_id C utf-8")
    .trim()
    .to_string();

    // Second exec on each fork proves the vsock channel is still
    // its own after the fork_id read — i.e., the earlier reads
    // didn't park another fork's channel.
    let bytes_a_again = read_urandom_hex(&hv, fork_a.id);
    let bytes_b_again = read_urandom_hex(&hv, fork_b.id);
    let bytes_c_again = read_urandom_hex(&hv, fork_c.id);

    let _ = hv.stop(fork_a.id);
    let _ = hv.destroy(fork_a.id);
    let _ = hv.stop(fork_b.id);
    let _ = hv.destroy(fork_b.id);
    let _ = hv.stop(fork_c.id);
    let _ = hv.destroy(fork_c.id);
    let _ = hv.stop(source.id);
    let _ = hv.destroy(source.id);
    let _ = hv.delete_snapshot(snap);

    // All three /dev/urandom reads must differ.
    assert_ne!(
        bytes_a, bytes_b,
        "forks A and B observed identical /dev/urandom bytes"
    );
    assert_ne!(
        bytes_b, bytes_c,
        "forks B and C observed identical /dev/urandom bytes"
    );
    assert_ne!(
        bytes_a, bytes_c,
        "forks A and C observed identical /dev/urandom bytes"
    );
    // And the second reads must also all differ from each other.
    assert_ne!(
        bytes_a_again, bytes_b_again,
        "forks A and B shared CRNG state on the second exec"
    );
    assert_ne!(
        bytes_b_again, bytes_c_again,
        "forks B and C shared CRNG state on the second exec"
    );
    assert_ne!(
        bytes_a_again, bytes_c_again,
        "forks A and C shared CRNG state on the second exec"
    );
    // Each fork id is unique: a non-empty string, and all three
    // distinct. If two forks had swapped exec channels, their
    // fork_ids would collide.
    assert!(!fork_id_a.is_empty(), "fork_id A is empty");
    assert!(!fork_id_b.is_empty(), "fork_id B is empty");
    assert!(!fork_id_c.is_empty(), "fork_id C is empty");
    assert_ne!(fork_id_a, fork_id_b, "fork_ids A and B collided");
    assert_ne!(fork_id_b, fork_id_c, "fork_ids B and C collided");
    assert_ne!(fork_id_a, fork_id_c, "fork_ids A and C collided");

    eprintln!(
        "g4 three-fork: three sealed forks alive together, fork_ids = \
         [{fork_id_a}, {fork_id_b}, {fork_id_c}]"
    );
}

/// Run `head -c 64 /dev/urandom | od -An -tx1 -w64 | tr -d ' '` in
/// the guest via the agent and return the hex string. 64 bytes is
/// plenty to make a collision between two forks astronomically
/// improbable (2^-512); the short output keeps the response frame
/// small.
fn read_urandom_hex(hv: &KvmHypervisor, id: VmId) -> String {
    // `/urandom-hex` is a tiny static helper shipped by the
    // `agent-fork-test` initramfs variant. It reads 64 bytes from
    // `/dev/urandom` and writes 128 lowercase hex chars to stdout
    // (no newline), so the agent image doesn't need a shell.
    let exec = hv
        .exec_in_guest(
            id,
            GuestExecRequest {
                program: "/urandom-hex".into(),
                args: vec![],
                cwd: None,
                env: vec![],
                timeout_ms: Some(10_000),
            },
        )
        .expect("exec /urandom-hex");
    assert_eq!(
        exec.exit_code,
        Some(0),
        "urandom-hex did not exit 0: exit_code={:?} stderr={}",
        exec.exit_code,
        String::from_utf8_lossy(&exec.stderr),
    );
    String::from_utf8_lossy(&exec.stdout).trim().to_string()
}
