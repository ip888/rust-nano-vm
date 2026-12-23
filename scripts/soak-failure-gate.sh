#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO_ROOT"

echo "== stage 4: build worker fixture =="
cargo build -p nanovm-vmm-child

echo "== stage 4: snapshot upload/artifact failures =="
cargo test -p snapshot --lib

echo "== stage 4: control-plane recovery and concurrency soak =="
cargo test -p control-plane --test recovery --test soak_failure -- --test-threads=1

echo "== stage 4: worker crash and process-resource leaks =="
cargo test -p nanovm-fleet --test end_to_end -- --test-threads=1

echo "== stage 4: cgroup/OOM isolation =="
cargo test -p nanovm-jailer --test end_to_end -- --test-threads=1

if [[ -e /dev/kvm ]]; then
    echo "== stage 4: real-KVM fork/restore soak =="
    NANOVM_SOAK_FORKS="${NANOVM_SOAK_FORKS:-10}" \
        cargo test -p vm-kvm --features kvm --test snapshot_fork_many_boot -- --nocapture
else
    echo "== stage 4: real-KVM soak skipped (/dev/kvm unavailable) =="
fi

echo "stage 4 soak/failure gate passed"
