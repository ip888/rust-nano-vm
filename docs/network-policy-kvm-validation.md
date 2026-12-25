# KVM-host validation commands for guest network policy

Companion to `docs/network-policy.md`. These commands are the
operator-side plumbing for the generated nftables ruleset (see
`crates/vm-core/src/nftables_ruleset.rs`). They need `root` /
`CAP_NET_ADMIN` on a Linux host with a real `/dev/kvm` and so cannot
run in the CI sandbox. Run them on a KVM-capable laptop or on the
pilot host once that lands.

## Pre-flight

```bash
# Required tools.
sudo apt-get update
sudo apt-get install -y nftables iproute2 iputils-ping curl

# Confirm /dev/kvm is reachable.
test -r /dev/kvm && echo "ok: /dev/kvm" || echo "missing /dev/kvm"
```

## 1. Hard-block smoke test (no VM needed)

Load the default-deny ruleset against a fake TAP interface and
verify that nft parses it and installs the hard-blocks.

```bash
# Create a dummy tap so the ruleset has an iifname to pin.
sudo ip tuntap add dev nanovm-tap-99 mode tap
sudo ip link set nanovm-tap-99 up

# Generate the ruleset for an empty allow-list ("default-deny
# everywhere") and feed it to nft.
cargo run --quiet --example gen_nft -- nanovm-tap-99 | sudo nft -f -

# Inspect: hard-blocks, blocked ports, no accepts.
sudo nft list table inet nanovm_abc123

# Teardown.
sudo nft delete table inet nanovm_abc123
sudo ip link del nanovm-tap-99
```

**Expected:** the `list table` output contains exactly the rules
emitted by `generate_ruleset` — hard-block drops for both `ip` and
`ip6`, the three SMTP port drops, no `counter accept` lines.

## 2. End-to-end: metadata address is unreachable from the guest

Needs a real VM on the KVM backend with a TAP backend wired. The
TAP+NAT path (virtio-net sub-PR #D) is not yet merged, so this
section is marked TODO until that PR lands.

```bash
# TODO after sub-PR #D:
# 1. Bring up a nanovm with net_backend=Tap and iface=nanovm-tap-XX.
# 2. From inside the guest:
#      curl -v --max-time 3 http://169.254.169.254/latest/meta-data/
#    Expect: `curl: (28) Connection timed out` — never a 200 OK.
# 3. From inside the guest, with an allow-list of 1.1.1.1/32:443:
#      curl -v --max-time 3 https://1.1.1.1/
#    Expect: successful TLS handshake.
# 4. Side-channel check: on the host, `sudo nft list ruleset`
#    shows the sandbox table with non-zero `counter drop` on the
#    169.254.0.0/16 rule.
```

## 3. Bandwidth + connection caps

These are not emitted by `nftables_ruleset.rs` yet; they land in a
separate module alongside the TAP/NAT datapath (`tc(8)` for
bandwidth, `nft meter` for connection count). Commands TBD.

## Reporting back

When you have run these commands, attach the `nft list table
inet nanovm_abc123` output to the "Verify real KVM on the laptop"
thread. Flag any rule whose generated form differs from the test
assertions in `crates/vm-core/src/nftables_ruleset.rs` — that would
be a generator bug, not an environment issue.
