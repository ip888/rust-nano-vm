//! Real-kernel test for [`vm_core::host_netsetup::scan_orphan_candidates`].
//!
//! Creates a sandbox in a fresh user+net namespace, then verifies the
//! scan returns the sandbox's TAP and matching nft table, and that
//! passing the pair to `reap_orphans_from_lists` deletes both.
//!
//! Skip pattern mirrors `host_netsetup_netns.rs`.

use std::process::{Command, Stdio};

use vm_core::host_netsetup::{
    reap_orphans_from_lists, reap_orphans_from_lists_excluding_live, scan_orphan_candidates,
    NetworkSandbox, SystemCommandRunner,
};
use vm_core::GuestNetworkPolicy;

const INNER_ENV: &str = "NANOVM_NETNS_INNER_SCAN";

fn tool_on_path(bin: &str) -> bool {
    Command::new("sh")
        .arg("-c")
        .arg(format!("command -v {bin}"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn can_unshare_netns() -> bool {
    Command::new("unshare")
        .args(["-Urn", "true"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[test]
fn scan_finds_our_tap_and_reap_removes_it_in_user_netns() {
    if std::env::var(INNER_ENV).ok().as_deref() == Some("1") {
        run_inner();
        return;
    }

    for tool in ["unshare", "ip", "nft"] {
        if !tool_on_path(tool) {
            eprintln!("skip: `{tool}` not on PATH");
            return;
        }
    }
    if !can_unshare_netns() {
        eprintln!("skip: kernel refuses `unshare -Urn`");
        return;
    }

    let self_exe = std::env::current_exe().expect("test binary path");
    let status = Command::new("unshare")
        .args(["-Urn", "--"])
        .arg(self_exe)
        .arg("--nocapture")
        .arg("--exact")
        .arg("scan_finds_our_tap_and_reap_removes_it_in_user_netns")
        .env(INNER_ENV, "1")
        .status()
        .expect("spawn unshare");
    assert!(status.success(), "inner netns run failed: {status}");
}

fn run_inner() {
    let sandbox_id = "scanorph_a1";
    let policy = GuestNetworkPolicy::default();

    // 1. Leak a sandbox deliberately to simulate SIGKILL: forget
    //    the handle so Drop does NOT run.
    {
        let sandbox = NetworkSandbox::create(&policy, sandbox_id, Box::new(SystemCommandRunner))
            .expect("NetworkSandbox::create must succeed");
        std::mem::forget(sandbox);
    }

    // 2. Scan finds our iface + derives the expected table name.
    let (ifaces, tables) = scan_orphan_candidates().expect("scan");
    let expected_iface = format!("nvt-{sandbox_id}");
    let expected_table = format!("nanovm_{sandbox_id}");
    assert!(
        ifaces.iter().any(|n| n == &expected_iface),
        "scan did not find `{expected_iface}`: {ifaces:?}"
    );
    assert!(
        tables.iter().any(|n| n == &expected_table),
        "scan did not derive `{expected_table}`: {tables:?}"
    );

    // 3. Reap with the real SystemCommandRunner. Both entries must
    //    be removed (count == 2).
    let runner = SystemCommandRunner;
    let removed = reap_orphans_from_lists(&runner, &ifaces, &tables);
    assert_eq!(
        removed,
        ifaces.len() + tables.len(),
        "reap failed to remove every scanned item"
    );

    // 4. Post-reap verification: `ip link show` and `nft list table`
    //    now fail for our names.
    let out = Command::new("ip")
        .args(["link", "show", &expected_iface])
        .output()
        .unwrap();
    assert!(!out.status.success(), "iface still present after reap");

    let out = Command::new("nft")
        .args(["list", "table", "inet", &expected_table])
        .output()
        .unwrap();
    assert!(!out.status.success(), "nft table still present after reap");

    // 5. Live-exclusion: create TWO sandboxes — a1 is a running VM,
    //    a2 is a crash-orphan from before — and prove the
    //    `_excluding_live` variant touches only the orphan.
    let live_id = "scanorph_b1";
    let orphan_id = "scanorph_b2";
    let live_sandbox = NetworkSandbox::create(&policy, live_id, Box::new(SystemCommandRunner))
        .expect("live sandbox");
    {
        let orphan = NetworkSandbox::create(&policy, orphan_id, Box::new(SystemCommandRunner))
            .expect("orphan sandbox");
        std::mem::forget(orphan);
    }

    let (ifaces, tables) = scan_orphan_candidates().expect("scan2");
    assert!(
        ifaces.iter().any(|n| n == &format!("nvt-{live_id}")),
        "scan must see live iface too"
    );
    assert!(
        ifaces.iter().any(|n| n == &format!("nvt-{orphan_id}")),
        "scan must see orphan iface"
    );

    let removed = reap_orphans_from_lists_excluding_live(
        &SystemCommandRunner,
        &ifaces,
        &tables,
        &[live_id.to_string()],
    );
    assert_eq!(
        removed, 2,
        "exactly the orphan's iface + table should be removed"
    );

    // Live interface + table must still be there.
    let out = Command::new("ip")
        .args(["link", "show", &format!("nvt-{live_id}")])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "live VM's iface was deleted by reap_excluding_live — isolation flaw"
    );
    let out = Command::new("nft")
        .args(["list", "table", "inet", &format!("nanovm_{live_id}")])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "live VM's nft table was deleted by reap_excluding_live — isolation flaw"
    );

    // Orphan is gone.
    let out = Command::new("ip")
        .args(["link", "show", &format!("nvt-{orphan_id}")])
        .output()
        .unwrap();
    assert!(!out.status.success(), "orphan iface not removed");

    // Clean up live sandbox at end so the netns teardown is tidy.
    drop(live_sandbox);
}
