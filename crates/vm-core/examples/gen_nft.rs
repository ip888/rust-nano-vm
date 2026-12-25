//! Tiny CLI that prints the generated nftables ruleset for a
//! default-deny sandbox to stdout, suitable for `nft -f -`.
//!
//! Usage:
//!   cargo run --example gen_nft -- <iface>
//!
//! Where `<iface>` is the host-side TAP interface (e.g.
//! `nanovm-tap-01`). Used by `docs/network-policy-kvm-validation.md`
//! to smoke-test the generator on a real KVM host.

use vm_core::{generate_ruleset, GuestNetworkPolicy, SandboxTableName};

fn main() {
    let mut args = std::env::args().skip(1);
    let iface = args.next().unwrap_or_else(|| {
        eprintln!("usage: gen_nft <iface>");
        std::process::exit(2);
    });
    let table =
        SandboxTableName::new("abc123").expect("built-in table id is valid by construction");
    let policy = GuestNetworkPolicy::default();
    match generate_ruleset(&policy, &table, &iface) {
        Ok(rs) => print!("{rs}"),
        Err(e) => {
            // Interface name validation rejects anything outside the
            // [A-Za-z0-9_-]{1,15} Linux IFNAMSIZ alphabet, so a
            // caller-supplied argv value cannot inject nft syntax.
            eprintln!("gen_nft: {e}");
            std::process::exit(2);
        }
    }
}
