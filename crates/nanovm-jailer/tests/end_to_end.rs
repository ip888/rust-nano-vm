//! End-to-end integration test for `nanovm-jailer`.
//!
//! Runs the real `nanovm-jailer` binary as a subprocess against a
//! tiny stand-in for `nanovm-vmm-child` (a `bash -c` one-liner the
//! jailer execs into). The stand-in writes its own cgroup path
//! back to the parent over a Unix socket, then sleeps. The parent
//! reads the kernel-recorded `memory.max` and `cpu.max` for that
//! cgroup and asserts they match the request.
//!
//! Auto-skips when:
//!
//! - Not on Linux.
//! - cgroup v2 isn't mounted at `/sys/fs/cgroup`.
//! - The test process's parent cgroup doesn't delegate `memory` +
//!   `cpu` (i.e. we're not under a systemd `Delegate=` unit and not
//!   running as root in an interactive shell with the controllers
//!   already enabled). This is the common case on dev hosts and on
//!   the GitHub-hosted CI runner.
//! - The test process can't `create_dir` a sentinel sub-cgroup
//!   (delegation might be subtree-only / rmdir-only).
//!
//! Skipped runs print a single `eprintln!` line explaining which
//! precondition failed; the test still PASSES, so the suite stays
//! green on hosts that can't exercise the real cgroup wiring. The
//! kernel-recorded value is the only thing we trust — the library
//! unit tests in `src/lib.rs` already cover the pure logic.

#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// True iff the host has cgroup v2 + memory/cpu delegated + we can
/// create a child cgroup. Returns the parent path on success. Every
/// failing precondition prints exactly one `SKIP:` line so a CI log
/// reader can see why the test was skipped instead of staring at a
/// silent green.
fn host_supports_test() -> Option<PathBuf> {
    if !Path::new(CGROUP_ROOT).is_dir() {
        eprintln!("SKIP: {CGROUP_ROOT} is not a directory");
        return None;
    }
    let own = match fs::read_to_string("/proc/self/cgroup") {
        Ok(s) => s,
        Err(e) => {
            eprintln!("SKIP: cannot read /proc/self/cgroup: {e}");
            return None;
        }
    };
    let Some(path) = own
        .lines()
        .find_map(|l| l.strip_prefix("0::"))
        .map(|s| s.to_owned())
    else {
        eprintln!("SKIP: /proc/self/cgroup has no `0::` line (legacy cgroup v1 host?)");
        return None;
    };
    let parent = if path == "/" {
        PathBuf::from(CGROUP_ROOT)
    } else {
        PathBuf::from(CGROUP_ROOT).join(path.trim_start_matches('/'))
    };
    // If a previous test invocation migrated us into `_jailer-init`,
    // walk back up one level so every test targets the same
    // top-level delegated parent (and cgroup.procs stays coherent
    // across repeated host_supports_test calls).
    let parent = if parent.file_name().and_then(|n| n.to_str())
        == Some(nanovm_jailer::INIT_LEAF)
    {
        parent.parent().map(Path::to_path_buf).unwrap_or(parent)
    } else {
        parent
    };
    // Try to set up delegation ourselves (the same path the jailer
    // takes). If this succeeds, the parent cgroup now has memory+cpu
    // in its subtree_control and we can run the real test. If it
    // fails — e.g. a sibling process still occupies the cgroup, or
    // the host doesn't expose cpu/memory controllers — skip with
    // the kernel-level reason.
    if let Err(e) = nanovm_jailer::prepare_delegated_cgroup(&parent, &["memory", "cpu"]) {
        eprintln!(
            "SKIP: cannot enable memory+cpu in {} subtree_control: {e}",
            parent.display()
        );
        return None;
    }
    let subtree = parent.join("cgroup.subtree_control");
    let enabled = match fs::read_to_string(&subtree) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("SKIP: cannot read {}: {e}", subtree.display());
            return None;
        }
    };
    let tokens: Vec<&str> = enabled.split_ascii_whitespace().collect();
    if !tokens.contains(&"memory") || !tokens.contains(&"cpu") {
        eprintln!(
            "SKIP: parent cgroup {} does not delegate memory+cpu \
             (subtree_control: {:?})",
            parent.display(),
            tokens
        );
        return None;
    }
    let probe = parent.join("nanovm-jailer-probe");
    match fs::create_dir(&probe) {
        Ok(_) => {
            let _ = fs::remove_dir(&probe);
        }
        Err(e) => {
            eprintln!(
                "SKIP: cannot create sub-cgroup under {}: {e}",
                parent.display()
            );
            return None;
        }
    }
    Some(parent)
}

/// Resolve the freshly-built `nanovm-jailer` binary in the cargo
/// target dir. cargo sets `CARGO_BIN_EXE_<name>` for any binary in
/// the package under test, so we don't have to guess the profile.
fn jailer_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_nanovm-jailer"))
}

/// Build a tiny shell stand-in for `nanovm-vmm-child` and return
/// its path. We can't reach for the real worker here: it spawns
/// vsock listeners and other backend-specific machinery that the
/// jailer test isn't responsible for. The shell stub does exactly
/// what we need to assert correctness: report its cgroup path to
/// the parent, then park.
fn make_worker_stub(dir: &Path, signal_path: &Path) -> PathBuf {
    let script = dir.join("worker.sh");
    // The stub reads its own cgroup path from /proc/self/cgroup
    // and writes it (plus the PID) to the signal file the test
    // watches. Then it parks for up to 30 seconds (the test kills
    // it long before that).
    let body = format!(
        "#!/bin/sh\n\
         set -e\n\
         awk -F: '/^0::/ {{ print $3 }}' /proc/self/cgroup > {signal}.path\n\
         echo $$ > {signal}.pid\n\
         touch {signal}.ready\n\
         sleep 30\n",
        signal = signal_path.display(),
    );
    fs::write(&script, body).expect("write worker stub");
    let mut perm = fs::metadata(&script).unwrap().permissions();
    perm.set_mode(0o755);
    fs::set_permissions(&script, perm).unwrap();
    script
}

fn make_oom_worker_stub(dir: &Path, signal_path: &Path) -> PathBuf {
    let script = dir.join("oom-worker.sh");
    let body = format!(
        "#!/bin/sh\n\
         set -e\n\
         touch {signal}.ready\n\
         exec awk 'BEGIN {{ for (i = 0; i < 33554432; i++) values[i] = i }}'\n",
        signal = signal_path.display(),
    );
    fs::write(&script, body).expect("write oom worker stub");
    let mut perm = fs::metadata(&script).unwrap().permissions();
    perm.set_mode(0o755);
    fs::set_permissions(&script, perm).unwrap();
    script
}

/// Poll for a file to appear, up to `timeout`. Returns true if it
/// showed up, false on timeout.
fn wait_for(path: &Path, timeout: Duration) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        if path.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

#[test]
fn jailer_applies_caps_and_execs_into_worker() {
    let Some(parent) = host_supports_test() else {
        return;
    };

    let dir = tempfile::tempdir().expect("tempdir");
    let signal = dir.path().join("worker-signal");
    let worker = make_worker_stub(dir.path(), &signal);

    // Pick a VM id that's unlikely to collide with anything else.
    let vm_id: u64 = (std::process::id() as u64) * 1_000_000 + 42;
    let cgroup_dir = parent.join(format!("nanovm-vm-{vm_id}"));
    // Best-effort cleanup from a prior failed run.
    let _ = fs::remove_dir(&cgroup_dir);

    let memory_mib: u64 = 64;
    let cpu_quota_pct: u32 = 25;
    let socket = dir.path().join("vm.sock");

    let mut child = Command::new(jailer_binary())
        .arg("--vm-id")
        .arg(vm_id.to_string())
        .arg("--memory-limit-mib")
        .arg(memory_mib.to_string())
        .arg("--cpu-quota-pct")
        .arg(cpu_quota_pct.to_string())
        .arg("--vmm-child-binary")
        .arg(&worker)
        .arg("--socket")
        .arg(&socket)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn jailer");

    let ready = signal.with_extension("ready");
    if !wait_for(&ready, Duration::from_secs(5)) {
        let _ = child.kill();
        let _ = fs::remove_dir(&cgroup_dir);
        panic!("worker stub never signalled ready (timeout)");
    }

    let mem_raw = fs::read_to_string(cgroup_dir.join("memory.max")).expect("read memory.max");
    let cpu_raw = fs::read_to_string(cgroup_dir.join("cpu.max")).expect("read cpu.max");
    assert_eq!(
        mem_raw.trim(),
        (memory_mib * 1024 * 1024).to_string(),
        "kernel-recorded memory.max ({mem_raw:?}) != requested {memory_mib} MiB"
    );
    let want_quota_us = (u64::from(cpu_quota_pct) * 100_000) / 100;
    assert_eq!(
        cpu_raw.trim(),
        format!("{want_quota_us} 100000"),
        "kernel-recorded cpu.max ({cpu_raw:?}) != requested"
    );

    let worker_cgroup =
        fs::read_to_string(signal.with_extension("path")).expect("read worker cgroup");
    assert!(
        worker_cgroup
            .trim()
            .ends_with(&format!("nanovm-vm-{vm_id}")),
        "worker landed in unexpected cgroup: {worker_cgroup:?}"
    );

    let _ = child.kill();
    let _ = child.wait();
    let mut tries = 0;
    while tries < 20 && fs::remove_dir(&cgroup_dir).is_err() {
        std::thread::sleep(Duration::from_millis(50));
        tries += 1;
    }
}

#[test]
fn jailer_memory_cap_contains_worker_oom_and_leaves_cgroup_cleanable() {
    let Some(parent) = host_supports_test() else {
        return;
    };

    let dir = tempfile::tempdir().expect("tempdir");
    let signal = dir.path().join("oom-signal");
    let worker = make_oom_worker_stub(dir.path(), &signal);
    let vm_id: u64 = (std::process::id() as u64) * 1_000_000 + 84;
    let cgroup_dir = parent.join(format!("nanovm-vm-{vm_id}"));
    let _ = fs::remove_dir(&cgroup_dir);

    let mut child = Command::new(jailer_binary())
        .arg("--vm-id")
        .arg(vm_id.to_string())
        .arg("--memory-limit-mib")
        .arg("16")
        .arg("--vmm-child-binary")
        .arg(&worker)
        .arg("--socket")
        .arg(dir.path().join("vm.sock"))
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn jailer");

    assert!(
        wait_for(&signal.with_extension("ready"), Duration::from_secs(5)),
        "oom worker never started"
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait for oom worker") {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "oom worker did not exit under memory cap"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        !status.success(),
        "memory-hungry worker unexpectedly succeeded"
    );

    let events =
        fs::read_to_string(cgroup_dir.join("memory.events")).expect("read memory.events after OOM");
    let oom_kill = events
        .lines()
        .find_map(|line| line.strip_prefix("oom_kill "))
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    assert!(oom_kill > 0, "worker exit was not a cgroup OOM: {events}");

    fs::remove_dir(&cgroup_dir).expect("empty cgroup is removable after OOM");
}

/// Spawn N jailers concurrently against the same delegated parent
/// and verify every one of them ends up with the requested caps
/// readable from the kernel. This exercises the parallel-safety
/// contract of `prepare_delegated_cgroup`: when the delegation setup
/// path runs multiple times at once, no process must race itself
/// into failure, and every per-VM cgroup must land with the right
/// `memory.max` / `cpu.max`.
#[test]
fn jailer_runs_in_parallel_under_one_delegated_parent() {
    let Some(parent) = host_supports_test() else {
        return;
    };

    const N: usize = 3;
    let dir = tempfile::tempdir().expect("tempdir");
    let base = (std::process::id() as u64) * 1_000_000;

    let mut handles: Vec<std::thread::JoinHandle<_>> = Vec::with_capacity(N);
    for i in 0..N {
        let parent = parent.clone();
        let dir = dir.path().to_path_buf();
        handles.push(std::thread::spawn(move || {
            // Each thread needs its own stub script path: `make_worker_stub`
            // always writes `worker.sh`, so concurrent callers to the same
            // `dir` would clobber each other and every jailer would end up
            // exec'ing a stub with the last writer's signal path.
            let stub_dir = dir.join(format!("worker-{i}"));
            fs::create_dir(&stub_dir).expect("per-thread stub dir");
            let signal = stub_dir.join("worker-signal");
            let worker = make_worker_stub(&stub_dir, &signal);
            let vm_id = base + 500 + i as u64;
            let cgroup_dir = parent.join(format!("nanovm-vm-{vm_id}"));
            let _ = fs::remove_dir(&cgroup_dir);
            let socket = dir.join(format!("vm-{i}.sock"));
            let memory_mib = 32u64 + i as u64;
            let cpu_quota_pct = 20u32 + (i as u32) * 10;
            let child = Command::new(jailer_binary())
                .arg("--vm-id")
                .arg(vm_id.to_string())
                .arg("--memory-limit-mib")
                .arg(memory_mib.to_string())
                .arg("--cpu-quota-pct")
                .arg(cpu_quota_pct.to_string())
                .arg("--vmm-child-binary")
                .arg(&worker)
                .arg("--socket")
                .arg(&socket)
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .spawn()
                .expect("spawn jailer");
            let ready = signal.with_extension("ready");
            let ok = wait_for(&ready, Duration::from_secs(10));
            (vm_id, cgroup_dir, memory_mib, cpu_quota_pct, child, ok)
        }));
    }

    let mut results = Vec::with_capacity(N);
    for h in handles {
        results.push(h.join().expect("jailer thread panicked"));
    }

    for (vm_id, cgroup_dir, memory_mib, cpu_quota_pct, mut child, ok) in results {
        assert!(ok, "vm {vm_id}: worker stub never signalled ready");
        let mem = fs::read_to_string(cgroup_dir.join("memory.max")).expect("read memory.max");
        let cpu = fs::read_to_string(cgroup_dir.join("cpu.max")).expect("read cpu.max");
        assert_eq!(
            mem.trim(),
            (memory_mib * 1024 * 1024).to_string(),
            "vm {vm_id}: memory.max mismatch"
        );
        let want_quota_us = (u64::from(cpu_quota_pct) * 100_000) / 100;
        assert_eq!(
            cpu.trim(),
            format!("{want_quota_us} 100000"),
            "vm {vm_id}: cpu.max mismatch"
        );
        let _ = child.kill();
        let _ = child.wait();
        let mut tries = 0;
        while tries < 40 && fs::remove_dir(&cgroup_dir).is_err() {
            std::thread::sleep(Duration::from_millis(50));
            tries += 1;
        }
    }
}
