# KVM-host validation commands for guest network policy

Companion to `docs/network-policy.md`. These commands are the
operator-side plumbing for the generated nftables ruleset (see
`crates/vm-core/src/nftables_ruleset.rs`) and the TAP + tc + nft
caps installed by `vm_core::host_netsetup::NetworkSandbox`. They
need `root` / `CAP_NET_ADMIN` on a Linux host with a real `/dev/kvm`
and so cannot run in the CI sandbox. Run them on a KVM-capable
laptop or on the pilot host.

**Guest networking is OFF by default** — `NetBackendChoice::default()`
is `Mock`. Selecting `Tap` today falls back to `Mock` with a loud
warning in `vm-kvm`; the Tap datapath only becomes the real path
after the acceptance checks below pass on real KVM.

Nothing in this doc is a one-command script. The one-command
driver that builds + runs the netns portion (no sudo needed) is
`scripts/egress-e2e.sh`.

## Pre-flight

```bash
# Required tools (one-time per laptop).
sudo apt-get update
sudo apt-get install -y nftables iproute2 iputils-ping curl util-linux

# Confirm /dev/kvm is reachable.
test -r /dev/kvm && echo "ok: /dev/kvm" || echo "missing /dev/kvm"

# Confirm nftables is ≥ 0.9.6 (required for `ct count`).
nft --version
```

## 1. Netns smoke (no sudo, no VM)

Runs the vm-core netns integration test. Exercises
`NetworkSandbox::create` → active → `teardown()` against the real
kernel inside an unprivileged user+net namespace, so the host's
interfaces and firewall are untouched. Also prints the generated
ruleset for eyeballing.

```bash
scripts/egress-e2e.sh
```

**Expected:** `test result: ok. 1 passed`, followed by a dump of
the default-deny ruleset the generator emits.

If the test prints `skip: kernel refuses unshare -Urn`, run:

```bash
sudo sysctl kernel.unprivileged_userns_clone=1
```

and re-run `scripts/egress-e2e.sh`.

## 2. Hard-block smoke test (sudo, no VM)

Loads the default-deny ruleset against a real TAP interface in the
host's main namespace and verifies that nft parses and installs
the hard-blocks.

```bash
# Create a dummy TAP so the ruleset has an iifname to pin.
sudo ip tuntap add dev nvt-smoke1 mode tap
sudo ip link set nvt-smoke1 up

# Generate the ruleset and feed it to nft.
cargo run --quiet -p vm-core --example gen_nft -- smoke1 nvt-smoke1 \
    | sudo nft -f -

# Inspect: hard-blocks, blocked ports, no accepts in default-deny.
sudo nft list table inet nanovm_smoke1

# Teardown.
sudo nft destroy table inet nanovm_smoke1
sudo ip link del nvt-smoke1
```

**Expected:** `list table` output contains the hard-block drops
for both `ip` and `ip6`, the three SMTP port drops, no
`counter accept` lines, and the terminal
`iifname "nvt-smoke1" counter drop comment "default-deny"` rule.

## 3. End-to-end: metadata and private ranges unreachable from a guest

Needs a real VM on the KVM backend. **Prerequisite not yet met:**
the virtio-net device does not currently accept the TAP fd handed
to it by `NetworkSandbox`, so `NetBackendChoice::Tap` falls back to
`Mock`. When the handoff lands, these are the acceptance checks
that unblock enabling guest networking.

```bash
# TODO when the virtio-net TAP handoff is wired:
# 1. Start a nanovm with:
#      net_backend = Tap
#      network_policy.allow_destinations = [ { kind: "ipv4_cidr",
#          addr: "1.1.1.1", prefix: 32, ports: [443] } ]
#      network_policy.bandwidth_bytes_per_sec = 10_000_000  # 10 MB/s
#      network_policy.max_connections       = 100
#      network_policy.new_tcp_conns_per_sec = 50
# 2. From the guest:
#      curl -v --max-time 3 http://169.254.169.254/latest/meta-data/
#      # Expect: connection timed out — never a 200 OK.
#      curl -v --max-time 3 http://10.0.0.1/
#      # Expect: connection timed out (RFC1918 hard-block).
#      curl -v --max-time 3 https://1.1.1.1/
#      # Expect: successful TLS handshake.
#      busybox nc -zv example.com 25
#      # Expect: refused — SMTP port-block.
# 3. On the host:
#      sudo nft list table inet nanovm_<id>
#      # Expect: non-zero `counter drop` on the 169.254.0.0/16 and
#      # 10.0.0.0/8 rules; non-zero on the port-25 rule.
#      sudo tc -s qdisc show dev nvt-<id>
#      # Expect: `tbf rate 80000000bit` with non-zero sent/dropped
#      # once the guest tried to burst past the cap.
# 4. Fan-out check (new-conn rate):
#      # From the guest, open 200 connections/second to 1.1.1.1:443.
#      # Expect: steady-state capped at ~50/s, extras dropped on the
#      # host's `new-conn-rate` counter.
# 5. Concurrent cap:
#      # From the guest, hold 150 concurrent connections to 1.1.1.1:443.
#      # Expect: only 100 succeed; 51st new conn drops on `max-conns`.
```

## 4. Orphan cleanup after SIGKILL

```bash
# TODO when a VM lifecycle wrapper exists:
# 1. Start a nanovm with Tap backend, note its nvt-<id> and
#    nanovm_<id> names.
# 2. `kill -9 <pid>` the VM process.
# 3. Verify the interface and table are still there:
#      ip link show nvt-<id> && sudo nft list table inet nanovm_<id>
# 4. Call `vm_core::host_netsetup::reap_orphans_from_lists` from
#    the control plane with those names.
# 5. Verify both are gone and no other nvt-* / nanovm_* names on
#    the host were touched.
```

## Sudo summary

- Step 1: **no sudo** (except for the one-time `sysctl` tweak).
- Step 2: **sudo required** — touches the host's default netns.
- Step 3: **sudo required** — VM + TAP + tc + nft ops in the
  host's default netns. Also needs `/dev/kvm`.
- Step 4: **sudo required** — same reason as step 3.

## Reporting back

When you have run these, attach the `nft list ruleset`,
`tc -s qdisc show` and guest `curl` outputs to the "Verify real
KVM on the laptop" thread. Flag any rule whose generated form
differs from the test assertions in
`crates/vm-core/src/nftables_ruleset.rs` or
`crates/vm-core/src/host_netsetup.rs` — that would be a generator
bug, not an environment issue.
