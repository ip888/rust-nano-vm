//! Integration test for [`virtio_net::TapDevice::attach`] against a
//! persistent TAP interface created out-of-band.
//!
//! Runs inside a user+net namespace, so it does not touch the host's
//! interfaces and needs no root. Skip-when-fixtures-missing pattern.

#![cfg(target_os = "linux")]

use std::process::{Command, Stdio};

use virtio_net::{NetworkBackend, TapDevice};

const INNER_ENV: &str = "NANOVM_VNET_ATTACH_INNER";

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
fn tap_attach_binds_to_existing_persistent_iface() {
    if std::env::var(INNER_ENV).ok().as_deref() == Some("1") {
        run_inner();
        return;
    }

    for tool in ["unshare", "ip"] {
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
        .arg("tap_attach_binds_to_existing_persistent_iface")
        .env(INNER_ENV, "1")
        .status()
        .expect("spawn unshare");
    assert!(status.success(), "inner netns run failed: {status}");
}

fn run_inner() {
    let iface = "attach-probe-1";

    // 1. Create a persistent TAP out-of-band (as NetworkSandbox
    //    would do via `ip tuntap add`).
    let s = Command::new("ip")
        .args(["tuntap", "add", "dev", iface, "mode", "tap"])
        .status()
        .expect("ip tuntap add");
    assert!(s.success(), "ip tuntap add failed");

    // 2. Attach a virtio-net TapDevice fd. Must succeed even though
    //    the interface already exists (no IFF_TUN_EXCL).
    let tap = TapDevice::attach(iface).expect("TapDevice::attach must succeed");
    assert_eq!(tap.name(), iface);

    // 3. read_frame on a down, un-bridged interface returns 0
    //    (WouldBlock, treated as "no frame"). Validates the
    //    non-blocking plumbing on the attached fd.
    let mut buf = [0u8; 2048];
    let n = tap.read_frame(&mut buf).expect("read_frame");
    assert_eq!(n, 0, "no frames expected on a down iface");

    // 4. Cleanup.
    drop(tap);
    let _ = Command::new("ip").args(["link", "del", iface]).status();
}
