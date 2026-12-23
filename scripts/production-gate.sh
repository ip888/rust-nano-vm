#!/usr/bin/env bash
# Stage 5 gate: the KVM image, the Cargo feature profiles and the Helm chart
# must agree. Static checks always run; `helm` is required when
# REQUIRE_HELM=1 (CI) and skipped with a notice otherwise.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO_ROOT"

DOCKERFILE=Dockerfile.kvm
CHART=deploy/helm/nanovm
fail() { echo "production-gate: FAIL: $*" >&2; exit 1; }

echo "== profiles: named production features compile =="
grep -q '^production = \["s3", "sqlite", "audit-sink"\]' crates/control-plane/Cargo.toml \
    || fail "control-plane production profile changed; update Dockerfile.kvm docs + this gate"
grep -q '^production = \["kvm", "virtio-net-smoltcp"\]' crates/nanovm-vmm-child/Cargo.toml \
    || fail "nanovm-vmm-child production profile changed"
cargo check --locked -p control-plane --features production --bins
cargo check --locked -p nanovm-vmm-child --features production

echo "== image: Dockerfile.kvm is pinned and uses the named profiles =="
[[ "$(grep -c -- '--features production' "$DOCKERFILE")" -eq 2 ]] \
    || fail "$DOCKERFILE must build both control-plane and nanovm-vmm-child with --features production"
if grep -E '^[^#]*--features' "$DOCKERFILE" | grep -Eq 'billing|marketplace'; then
    fail "$DOCKERFILE must not enable billing/marketplace features"
fi
unpinned="$(grep -E '^FROM ' "$DOCKERFILE" | grep -v '@sha256:[0-9a-f]\{64\}' || true)"
[[ -z "$unpinned" ]] || fail "unpinned base image(s): $unpinned"
grep -q -- '--locked' "$DOCKERFILE" || fail "cargo build must use --locked"
toolchain="$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml)"
grep -q "^FROM rust:${toolchain}-bookworm@" "$DOCKERFILE" \
    || fail "builder image must be rust:${toolchain} to match rust-toolchain.toml"
grep -Eq '^(KERNEL|ROOTFS)_SHA="[0-9a-f]{64}"' tools/kvm-images/fetch.sh \
    && ! grep -Eq '^(KERNEL|ROOTFS)_SHA="SKIP"' tools/kvm-images/fetch.sh \
    || fail "tools/kvm-images/fetch.sh must pin both SHA-256 digests"

image_env() { sed -n "s/^ENV $1=\(.*\)/\1/p" "$DOCKERFILE" | tr -d '"'; }
[[ "$(image_env NANOVM_BACKEND)" == "mock" ]] \
    || fail "image must not default to the fleet backend"

echo "== env: every NANOVM_* the chart sets is read by the server =="
known="$(grep -rhoE '"NANOVM_[A-Z_0-9]+"|NANOVM_[A-Z_0-9]+' crates/control-plane/src | tr -d '"' | sort -u)"
for var in $(grep -ohE 'NANOVM_[A-Z_0-9]+' "$CHART"/templates/deployment.yaml | sort -u); do
    grep -qx "$var" <<<"$known" || fail "chart sets $var but the control plane never reads it"
done

if ! command -v helm >/dev/null 2>&1; then
    [[ "${REQUIRE_HELM:-0}" != "1" ]] || fail "helm is required (REQUIRE_HELM=1) but not installed"
    echo "== helm not installed: lint/render checks SKIPPED =="
    echo "production gate passed (static checks only)"
    exit 0
fi

echo "== helm: lint + render matrix =="
render() { helm template gate "$CHART" --set config.apiTokens=gate:tok "$@"; }
helm lint "$CHART" --set config.apiTokens=gate:tok
helm lint "$CHART" --set config.apiTokens=gate:tok \
    --set config.backend=fleet --set config.fleet.prerequisitesConfirmed=true

default_render="$(render)"
grep -q 'name: NANOVM_BACKEND$' <<<"$default_render" || fail "chart must always set NANOVM_BACKEND"
[[ "$(grep -A1 'name: NANOVM_BACKEND$' <<<"$default_render" | tail -1 | tr -d ' "')" == "value:$(image_env NANOVM_BACKEND)" ]] \
    || fail "chart default backend disagrees with Dockerfile.kvm ENV NANOVM_BACKEND"
grep -q 'claimName: gate-nanovm-state' <<<"$default_render" || fail "default render must mount the state PVC"
grep -q 'path: /readyz' <<<"$default_render" || fail "readiness probe must use /readyz"
grep -q 'startupProbe' <<<"$default_render" || fail "startupProbe missing"
grep -q 'readOnlyRootFilesystem: true' <<<"$default_render" || fail "root filesystem must be read-only"
grep -q 'type: Recreate' <<<"$default_render" || fail "Deployment strategy must be Recreate"
! grep -q 'dev-kvm' <<<"$default_render" || fail "mock backend must not mount /dev/kvm"
! grep -q 'billing\|STRIPE' <<<"$default_render" || fail "chart must not wire billing"

fleet_render="$(render --set config.backend=fleet --set config.fleet.prerequisitesConfirmed=true)"
grep -q 'value: "kvm-fleet"' <<<"$fleet_render" || fail "fleet render must label backend kvm-fleet"
grep -q 'mountPath: /dev/kvm' <<<"$fleet_render" || fail "fleet render must mount /dev/kvm"
grep -q 'NANOVM_FLEET_SNAPSHOT_ROOT' <<<"$fleet_render" || fail "fleet render must set the snapshot root"
fleet_root="$(grep -A1 'NANOVM_FLEET_SNAPSHOT_ROOT' <<<"$fleet_render" | tail -1 | sed 's/.*value: //' | tr -d '"')"
[[ "$fleet_root" == "$(image_env NANOVM_FLEET_SNAPSHOT_ROOT)" ]] \
    || fail "chart fleet snapshotRoot ($fleet_root) disagrees with Dockerfile.kvm"

render --set persistence.enabled=false | grep -q 'emptyDir' || fail "persistence=false must fall back to emptyDir"

expect_fail() {
    local why="$1"; shift
    if render "$@" >/dev/null 2>&1; then fail "render should have been rejected: $why"; fi
}
expect_fail "fleet without confirmation" --set config.backend=fleet
expect_fail "fleet without /dev/kvm wiring" --set config.backend=fleet \
    --set config.fleet.prerequisitesConfirmed=true --set kvm.enabled=false
expect_fail "unknown backend" --set config.backend=kvm
expect_fail "multi-replica with persistence" --set replicaCount=2
expect_fail "empty tokens" --set config.apiTokens=

echo "production gate passed"
