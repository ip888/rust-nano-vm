//! End-to-end test for `ProcessFleet`.
//!
//! Drives the fleet against the **real** `nanovm-vmm-child`
//! binary (mock backend) but stubs the jailer out with a shell
//! script that just `exec`s into the worker without touching
//! cgroups. That lets the test run on any host — even ones
//! without cgroup v2 delegation. The cgroup wiring itself has
//! its own integration test in `crates/nanovm-jailer/tests`.
//!
//! What we assert here is the orchestration loop:
//!
//! - `ProcessFleet::create_vm` spawns the jailer, waits for the
//!   worker's socket, runs the IPC handshake, and round-trips
//!   `CreateVm` to a real worker.
//! - Lifecycle ops (`start`, `stop`, `state`, `vm_meta`,
//!   `snapshot`, `restore`, `list_vms`, `list_snapshots`,
//!   `delete_snapshot`, `snapshot_meta`) round-trip through the
//!   persistent stream.
//! - `destroy` cooperatively shuts the worker down and removes
//!   it from the fleet map.
//! - `Drop` on the fleet kills any leaked worker.

#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use nanovm_fleet::{FleetConfig, ProcessFleet};
use vm_core::{Hypervisor, VmConfig, VmState};

/// Resolve the freshly-built `nanovm-vmm-child` binary from the
/// workspace target dir. cargo only sets `CARGO_BIN_EXE_<name>`
/// for binaries IN the package under test, so we fall back to
/// scanning sibling target dirs.
fn vmm_child_binary() -> PathBuf {
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("target")
        });
    // Try debug first (test run), then release (CI release-mode).
    for profile in ["debug", "release"] {
        let candidate = target_dir.join(profile).join("nanovm-vmm-child");
        if candidate.exists() {
            return candidate;
        }
    }
    panic!(
        "could not locate nanovm-vmm-child binary; \
         ran `cargo test -p nanovm-fleet` without `cargo build -p nanovm-vmm-child` first?"
    );
}

/// Build a shell stub that ignores every jailer-specific arg
/// except the binary, socket and required peer UID, then exec the worker
/// directly. This lets the test exercise the orchestration loop
/// on any Linux host without needing cgroup v2 delegation.
fn make_stub_jailer(dir: &Path) -> PathBuf {
    let script = dir.join("stub-jailer.sh");
    let body = r#"#!/bin/sh
EXPECTED=""
WORKER=""
SOCKET=""
while [ $# -gt 0 ]; do
    case "$1" in
        --vmm-child-binary) WORKER="$2"; shift 2 ;;
        --socket) SOCKET="$2"; shift 2 ;;
        --expected-peer-uid) EXPECTED="$2"; shift 2 ;;
        *) shift ;;
    esac
done
[ -n "$EXPECTED" ] || exit 2
exec "$WORKER" --socket "$SOCKET" --expected-peer-uid "$EXPECTED"
"#;
    fs::write(&script, body).expect("write stub");
    let mut perm = fs::metadata(&script).unwrap().permissions();
    perm.set_mode(0o755);
    fs::set_permissions(&script, perm).unwrap();
    script
}

fn make_fleet_with_warm(dir: &Path, warm_pool_size: usize) -> Arc<ProcessFleet> {
    let cfg = FleetConfig {
        jailer_binary: make_stub_jailer(dir),
        vmm_child_binary: vmm_child_binary(),
        socket_dir: dir.join("sockets"),
        snapshot_root: dir.join("snapshots"),
        default_memory_limit_mib: None,
        default_cpu_quota_pct: None,
        cgroup_parent: None,
        spawn_timeout: Duration::from_secs(10),
        warm_pool_size,
    };
    Arc::new(ProcessFleet::new(cfg).expect("construct fleet"))
}

fn make_fleet(dir: &Path) -> Arc<ProcessFleet> {
    make_fleet_with_warm(dir, 0)
}

#[test]
fn create_then_destroy_roundtrips_through_a_real_worker() {
    let dir = tempfile::tempdir().unwrap();
    let fleet = make_fleet(dir.path());

    let h = fleet
        .create_vm(&VmConfig::default())
        .expect("create_vm via fleet");
    // The fleet always returns the orchestrator-side id (1 for
    // the first VM); the worker's internal id is overwritten.
    assert_eq!(h.id.0, 1);
    assert_eq!(h.state, VmState::Created);

    // start → stop → state should round-trip.
    fleet.start(h.id).expect("start");
    assert_eq!(fleet.state(h.id).expect("state"), VmState::Running);
    fleet.stop(h.id).expect("stop");
    assert_eq!(fleet.state(h.id).expect("state"), VmState::Stopped);

    // list_vms reflects the live worker.
    let live = fleet.list_vms().expect("list");
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].id, h.id);

    // destroy removes from the fleet map; subsequent state() is UnknownVm.
    fleet.destroy(h.id).expect("destroy");
    assert!(matches!(
        fleet.state(h.id).unwrap_err(),
        vm_core::VmError::UnknownVm(_)
    ));
    assert!(fleet.list_vms().unwrap().is_empty());
}

#[test]
fn snapshot_captures_id_and_lists() {
    // PR-4 supports snapshot (the owning worker's local capture).
    // restore() is intentionally Unsupported on the fleet until
    // PR-5 wires snapshot transfer via the durable store.
    let dir = tempfile::tempdir().unwrap();
    let fleet = make_fleet(dir.path());

    let h = fleet.create_vm(&VmConfig::default()).expect("create_vm");
    fleet.start(h.id).expect("start");
    let snap = fleet.snapshot(h.id).expect("snapshot");
    assert!(snap.0 >= 1);

    // The snapshot must show up in list_snapshots.
    let snaps = fleet.list_snapshots().expect("list snapshots");
    assert!(snaps.contains(&snap));

    fleet.destroy(h.id).expect("destroy");
}

#[test]
fn restore_unknown_snapshot_returns_unknown_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let fleet = make_fleet(dir.path());
    assert!(matches!(
        fleet.restore(vm_core::SnapshotId(9999)).unwrap_err(),
        vm_core::VmError::UnknownSnapshot(_)
    ));
}

#[test]
fn restore_roundtrips_via_export_and_adopt_to_a_fresh_worker() {
    // The fork-from-snapshot story: owner worker exports the
    // snapshot dir → fleet spawns a fresh worker → that worker
    // adopts the dir and runs Restore. The result is a new VM
    // hosted by a NEW process / cgroup, not the owner's worker.
    let dir = tempfile::tempdir().unwrap();
    let fleet = make_fleet(dir.path());

    let h = fleet.create_vm(&VmConfig::default()).expect("create_vm");
    fleet.start(h.id).expect("start");
    let snap = fleet.snapshot(h.id).expect("snapshot");

    let restored = fleet.restore(snap).expect("restore");
    assert_ne!(restored.id, h.id, "restore must assign a fresh vm_id");
    let live = fleet.list_vms().expect("list_vms");
    assert_eq!(live.len(), 2);

    // Enriching GET /v1/vms must not replace both ids by worker-local 1.
    for handle in &live {
        assert_eq!(fleet.vm_meta(handle.id).unwrap().id, handle.id);
    }
    // Both workers should be addressable independently.
    assert!(fleet.state(h.id).is_ok());
    assert!(fleet.state(restored.id).is_ok());

    fleet.destroy(h.id).expect("destroy original");
    fleet.destroy(restored.id).expect("destroy restored");
}

#[test]
fn adopted_snapshot_survives_original_worker_destroy() {
    let dir = tempfile::tempdir().unwrap();
    let fleet = make_fleet(dir.path());
    let vm = fleet.create_vm(&VmConfig::default()).expect("create_vm");
    fleet.start(vm.id).expect("start");
    let original = fleet.snapshot(vm.id).expect("snapshot");
    let export_dir = fleet
        .snapshot_export_dir(original)
        .expect("export dir")
        .expect("on-disk snapshot");

    let adopted = fleet.snapshot_adopt(&export_dir).expect("adopt");
    assert_eq!(fleet.list_vms().unwrap().len(), 1, "keeper is not a VM");
    assert!(matches!(
        fleet.destroy(vm_core::VmId(2)).unwrap_err(),
        vm_core::VmError::UnknownVm(_)
    ));
    fleet.destroy(vm.id).expect("destroy original worker");
    assert!(fleet.list_vms().unwrap().is_empty());
    assert!(
        fleet.list_snapshots().unwrap().contains(&original),
        "source VM snapshots must survive worker destruction"
    );

    let restored = fleet.restore(adopted).expect("restore adopted snapshot");
    assert_eq!(fleet.list_vms().unwrap().len(), 1);
    fleet.destroy(restored.id).expect("destroy restored");
    fleet.delete_snapshot(adopted).expect("delete adopted");
    fleet.delete_snapshot(original).expect("delete promoted");
    assert!(fleet.list_snapshots().unwrap().is_empty());
}

#[test]
fn deleting_one_promoted_snapshot_keeps_shared_keeper_routes_alive() {
    let dir = tempfile::tempdir().unwrap();
    let fleet = make_fleet(dir.path());
    let vm = fleet.create_vm(&VmConfig::default()).expect("create_vm");
    fleet.start(vm.id).expect("start");
    let first = fleet.snapshot(vm.id).expect("first snapshot");
    let second = fleet.snapshot(vm.id).expect("second snapshot");

    fleet.destroy(vm.id).expect("destroy source VM");
    fleet
        .delete_snapshot(first)
        .expect("delete first promoted snapshot");
    let restored = fleet
        .restore(second)
        .expect("second promoted snapshot remains usable");

    fleet.destroy(restored.id).expect("destroy restored VM");
    fleet
        .delete_snapshot(second)
        .expect("delete second snapshot");
    assert!(fleet.list_snapshots().unwrap().is_empty());
}

#[test]
fn destroy_unknown_vm_returns_unknown_vm() {
    let dir = tempfile::tempdir().unwrap();
    let fleet = make_fleet(dir.path());
    assert!(matches!(
        fleet.destroy(vm_core::VmId(999)).unwrap_err(),
        vm_core::VmError::UnknownVm(_)
    ));
}

#[test]
fn warm_pool_pre_spawns_workers_at_construction() {
    let dir = tempfile::tempdir().unwrap();
    let fleet = make_fleet_with_warm(dir.path(), 2);
    // After `new()` the pool should be at target depth.
    assert_eq!(fleet.warm_pool_len(), 2);
}

#[test]
fn create_vm_pops_from_warm_pool_and_refills() {
    let dir = tempfile::tempdir().unwrap();
    let fleet = make_fleet_with_warm(dir.path(), 1);
    assert_eq!(fleet.warm_pool_len(), 1);
    let h = fleet.create_vm(&VmConfig::default()).expect("create_vm");
    // After the create the pool should have refilled back to 1.
    assert_eq!(fleet.warm_pool_len(), 1);
    fleet.destroy(h.id).expect("destroy");
}

#[test]
fn fleet_drop_kills_lingering_workers() {
    // Create a VM, then drop the fleet without explicit destroy.
    // The Worker's Drop should SIGKILL the jailer subprocess and
    // remove the socket file.
    let dir = tempfile::tempdir().unwrap();
    let socket = {
        let fleet = make_fleet(dir.path());
        let h = fleet.create_vm(&VmConfig::default()).expect("create_vm");
        // Record the socket path we expect to be cleaned up.
        dir.path()
            .join("sockets")
            .join(format!("vm-{}.sock", h.id.0))
    };
    // After drop, the socket file must be gone.
    assert!(
        !socket.exists(),
        "socket {} should be cleaned up by Worker::Drop",
        socket.display()
    );
}

#[test]
fn crashed_worker_is_reaped_and_all_routes_are_evicted() {
    let dir = tempfile::tempdir().unwrap();
    let fleet = make_fleet(dir.path());
    let vm = fleet.create_vm(&VmConfig::default()).expect("create_vm");
    let snapshot = fleet.snapshot(vm.id).expect("snapshot");
    let pid = fleet.worker_pid(vm.id).expect("worker pid");

    let status = std::process::Command::new("kill")
        .arg("-KILL")
        .arg(pid.to_string())
        .status()
        .expect("invoke kill");
    assert!(status.success());
    std::thread::sleep(Duration::from_millis(100));

    let error = fleet
        .state(vm.id)
        .expect_err("crashed worker state must fail");
    assert!(matches!(error, vm_core::VmError::Backend(_)));
    assert_eq!(fleet.worker_count(), 0);
    assert_eq!(fleet.snapshot_route_count(), 0);
    assert!(fleet.list_vms().unwrap().is_empty());
    assert!(fleet.list_snapshots().unwrap().is_empty());
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "crashed worker {pid} was not reaped"
    );
    let socket = dir
        .path()
        .join("sockets")
        .join(format!("vm-{}.sock", vm.id.0));
    assert!(!socket.exists(), "crashed worker socket leaked");
    assert!(matches!(
        fleet.delete_snapshot(snapshot),
        Err(vm_core::VmError::UnknownSnapshot(id)) if id == snapshot
    ));
}

fn process_fd_count() -> usize {
    fs::read_dir("/proc/self/fd").unwrap().count()
}

fn process_thread_count() -> usize {
    fs::read_dir("/proc/self/task").unwrap().count()
}

#[test]
fn repeated_worker_lifecycle_does_not_leak_fds_sockets_or_threads() {
    const CHILD_ENV: &str = "NANOVM_FLEET_LEAK_TEST_CHILD";
    if std::env::var_os(CHILD_ENV).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("repeated_worker_lifecycle_does_not_leak_fds_sockets_or_threads")
            .arg("--nocapture")
            .arg("--test-threads=1")
            .env(CHILD_ENV, "1")
            .status()
            .expect("run isolated fleet leak test");
        assert!(status.success(), "isolated fleet leak test failed");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let fleet = make_fleet(dir.path());
    let fd_baseline = process_fd_count();
    let thread_baseline = process_thread_count();

    for _ in 0..40 {
        let vm = fleet.create_vm(&VmConfig::default()).expect("create_vm");
        fleet.destroy(vm.id).expect("destroy");
    }

    assert_eq!(fleet.worker_count(), 0);
    assert_eq!(
        fs::read_dir(dir.path().join("sockets"))
            .unwrap()
            .filter_map(Result::ok)
            .count(),
        0,
        "worker sockets leaked"
    );
    assert!(
        process_fd_count() <= fd_baseline + 2,
        "fd leak: baseline={fd_baseline}, current={}",
        process_fd_count()
    );
    assert!(
        process_thread_count() <= thread_baseline + 2,
        "thread leak: baseline={thread_baseline}, current={}",
        process_thread_count()
    );
}

#[test]
fn repeated_cross_worker_restore_remains_stable() {
    let dir = tempfile::tempdir().unwrap();
    let fleet = make_fleet(dir.path());
    let vm = fleet.create_vm(&VmConfig::default()).expect("create_vm");
    fleet.start(vm.id).expect("start");
    let snapshot = fleet.snapshot(vm.id).expect("snapshot");

    for _ in 0..16 {
        let restored = fleet.restore(snapshot).expect("restore");
        assert_ne!(restored.id, vm.id);
        fleet.destroy(restored.id).expect("destroy restored");
    }

    fleet.destroy(vm.id).expect("destroy source");
    fleet.delete_snapshot(snapshot).expect("delete snapshot");
    assert_eq!(fleet.worker_count(), 0);
    assert_eq!(fleet.snapshot_route_count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fleet_can_drop_inside_server_runtime() {
    let dir = tempfile::tempdir().unwrap();
    drop(make_fleet(dir.path()));
    assert_eq!(
        fs::read_dir(dir.path().join("snapshots")).unwrap().count(),
        0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fleet_serves_async_handlers() {
    tokio::spawn(async {
        let dir = tempfile::tempdir().unwrap();
        let fleet = make_fleet_with_warm(dir.path(), 1);
        let vm = fleet.create_vm(&VmConfig::default()).unwrap();
        fleet.start(vm.id).unwrap();
        assert_eq!(fleet.state(vm.id).unwrap(), VmState::Running);
        fleet.destroy(vm.id).unwrap();
        assert!(fleet.list_vms().unwrap().is_empty());
    })
    .await
    .expect("REST worker task");
}

#[tokio::test]
async fn fleet_supports_a_current_thread_caller() {
    let dir = tempfile::tempdir().unwrap();
    let fleet = make_fleet(dir.path());
    let vm = fleet.create_vm(&VmConfig::default()).unwrap();
    fleet.destroy(vm.id).unwrap();
}

#[test]
fn oversized_messages_preserve_vm_and_snapshot_routes() {
    let dir = tempfile::tempdir().unwrap();
    let fleet = make_fleet(dir.path());
    let id = fleet.create_vm(&VmConfig::default()).unwrap().id;
    fleet.start(id).unwrap();
    let snap = fleet.snapshot(id).unwrap();
    let check = || {
        assert_eq!(fleet.state(id).unwrap(), VmState::Running);
        assert!(fleet.list_snapshots().unwrap().contains(&snap));
        assert_eq!(fleet.snapshot_meta(snap).unwrap().id, snap);
    };
    let request_error = fleet
        .write_file(
            id,
            "/tmp/test".into(),
            vec![255; vmm_ipc::DEFAULT_MAX_FRAME_BYTES / 4],
            0o600,
        )
        .unwrap_err();
    assert!(request_error.to_string().contains("frame too large"));
    check();

    // The mock runs the command locally. A zero byte takes two bytes
    // in the JSON array, including its separator.
    let response_error = fleet
        .exec_in_guest(
            id,
            vm_core::GuestExecRequest {
                program: "head".into(),
                args: vec![
                    "-c".into(),
                    (vmm_ipc::DEFAULT_MAX_FRAME_BYTES / 2).to_string(),
                    "/dev/zero".into(),
                ],
                cwd: None,
                env: vec![],
                timeout_ms: None,
            },
        )
        .unwrap_err();
    assert!(response_error
        .to_string()
        .contains("response exceeded IPC limit"));
    check();
    fleet.destroy(id).unwrap();
}
