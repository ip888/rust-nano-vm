#!/usr/bin/env bash
# Egress policy end-to-end sanity on a real-KVM host (laptop).
#
# Runs the vm-core netns integration test (which exercises
# NetworkSandbox::create against real `ip` + `nft`) and then prints
# the generated ruleset so a human can eyeball it.
#
# Does NOT require a VM — this is the host-side half of PR 7. The
# matching guest-side check (guest tries to reach 169.254.169.254
# and is dropped) runs from the "Verify real KVM on the laptop"
# thread once a VM can be built with VmConfig.net_backend = Tap.
#
# Requirements (checked by the test; missing ones are skipped):
#   - iproute2 (`ip`)
#   - nftables (`nft`)
#   - util-linux (`unshare`)
#   - unprivileged user namespaces enabled (default on most
#     distros; Debian may need `sysctl kernel.unprivileged_userns_clone=1`)
#
# Usage:
#   scripts/egress-e2e.sh                # runs test + prints ruleset
#   scripts/egress-e2e.sh --test-only    # skips the stand-alone nft dump
#
set -euo pipefail

cd "$(dirname "$0")/.."

echo "== 1. Run netns integration test =="
cargo test -p vm-core --test host_netsetup_netns -- --nocapture

if [[ "${1:-}" == "--test-only" ]]; then
    exit 0
fi

echo
echo "== 2. Generate a default-deny ruleset (no load, no root) =="
# Uses the gen_nft example to dump the ruleset the generator produces
# for a sample sandbox id. The test above already loads a real ruleset
# into a netns, so this is a readability aid only.
cargo run -q -p vm-core --example gen_nft -- sample sample

echo
echo "== 3. (manual) Attach to a running VM =="
cat <<'EOF'
To exercise the full guest → host path on the laptop, run (as root):

  sudo scripts/egress-e2e-with-vm.sh   # not in tree yet — see
                                       # docs/network-policy-kvm-validation.md

The acceptance criteria (from "Verify real KVM on the laptop"):
  - guest curl to 169.254.169.254:80      -> connection fails
  - guest curl to 10.0.0.1:22              -> connection fails
  - guest smtp dial to any host port 25    -> connection fails
  - guest curl to an allow-listed host     -> succeeds
  - `nft list table inet nanovm_<id>`      -> shows per-sandbox counters
                                              that increment on blocked attempts
EOF
