//! Real-kernel integration test for [`vm_core::host_netsetup::NetworkSandbox`].
//!
//! Runs inside a fresh `CLONE_NEWUSER|CLONE_NEWNET` namespace via `unshare(1)`
//! so it does not touch the host's interfaces or firewall and needs no root.
//! The test re-executes itself inside the namespace through an env-var
//! handshake:
//!
//!   NANOVM_NETNS_INNER=1 ─► skips the unshare step and runs the body.
//!   (unset)              ─► spawns `unshare -Urn <self>` and runs there.
//!
//! The test is skipped (passes with a message) when any of the prerequisites
//! are missing:
//!   - `unshare`, `ip`, `nft` not on PATH
//!   - `unshare -Urn true` fails (kernel does not allow unprivileged netns,
//!     e.g. Debian with `kernel.unprivileged_userns_clone=0`)
//!
//! This follows the same skip-when-fixtures-missing pattern as the
//! `vm-kvm/tests/*_boot.rs` suite so portable CI stays green.

use std::process::{Command, Stdio};

use vm_core::host_netsetup::{NetworkSandbox, SystemCommandRunner};
use vm_core::GuestNetworkPolicy;

const INNER_ENV: &str = "NANOVM_NETNS_INNER";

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
fn network_sandbox_end_to_end_in_user_netns() {
    if std::env::var(INNER_ENV).ok().as_deref() == Some("1") {
        run_inner();
        return;
    }

    for tool in ["unshare", "ip", "nft"] {
        if !tool_on_path(tool) {
            eprintln!(
                "skip: `{tool}` not on PATH — install iproute2 / nftables / util-linux to run"
            );
            return;
        }
    }
    if !can_unshare_netns() {
        eprintln!(
            "skip: kernel refuses `unshare -Urn` — \
             set kernel.unprivileged_userns_clone=1 to run"
        );
        return;
    }

    let self_exe = std::env::current_exe().expect("test binary path");
    let status = Command::new("unshare")
        .args(["-Urn", "--"])
        .arg(self_exe)
        .arg("--nocapture")
        .arg("--exact")
        .arg("network_sandbox_end_to_end_in_user_netns")
        .env(INNER_ENV, "1")
        .status()
        .expect("spawn unshare");
    assert!(status.success(), "inner netns run failed: {status}");
}

fn run_inner() {
    // The TAP prefix "nvt-" + 11-byte id fits IFNAMSIZ-1 = 15.
    let sandbox_id = "nvtest_end2";

    let policy = GuestNetworkPolicy::default();
    let mut sandbox = NetworkSandbox::create(
        &policy,
        sandbox_id,
        Box::new(SystemCommandRunner::default()),
    )
    .expect("NetworkSandbox::create must succeed in a fresh netns");

    // 1. Interface was created.
    let iface = sandbox.iface().to_owned();
    assert!(iface.starts_with("nvt-"));
    let out = Command::new("ip")
        .args(["link", "show", &iface])
        .output()
        .expect("ip link show");
    assert!(
        out.status.success(),
        "`ip link show {iface}` failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // 2. Chain is loaded with per-sandbox default-deny.
    let out = Command::new("nft")
        .args(["list", "ruleset"])
        .output()
        .expect("nft list ruleset");
    assert!(out.status.success(), "nft list ruleset failed");
    let ruleset = String::from_utf8_lossy(&out.stdout);
    let expected_table = format!("table inet nanovm_{sandbox_id}");
    assert!(
        ruleset.contains(&expected_table),
        "expected `{expected_table}` in loaded ruleset, got:\n{ruleset}"
    );
    // Hard-block rules reference our iface explicitly. This holds
    // both with chain `policy drop` (the current base) and with
    // `policy accept` + terminal-drop (the PR #387 fix) stacked on
    // top of this branch.
    let iif_marker = format!("iifname \"{iface}\"");
    assert!(
        ruleset.contains(&iif_marker),
        "expected iif-scoped rules for `{iface}` in loaded ruleset, got:\n{ruleset}"
    );
    assert!(
        ruleset.contains("hard-block"),
        "expected hard-block drop rules in loaded ruleset"
    );

    // 3. Teardown removes both the interface and the table.
    sandbox.teardown().expect("teardown must succeed");

    let out = Command::new("ip")
        .args(["link", "show", &iface])
        .output()
        .expect("ip link show post-teardown");
    assert!(
        !out.status.success(),
        "interface `{iface}` must be gone after teardown"
    );

    let out = Command::new("nft")
        .args(["list", "ruleset"])
        .output()
        .expect("nft list ruleset post-teardown");
    let post = String::from_utf8_lossy(&out.stdout);
    assert!(
        !post.contains(&expected_table),
        "table `{expected_table}` must be gone after teardown, ruleset:\n{post}"
    );
}
