#!/usr/bin/env bash
# G4 verifier (host-side): run nanovm-jvm-bench against the entropy
# probe initramfs, parse the serial dumps for NANOVM_ENTROPY_PROBE
# tag=fork lines, and PASS only if every measured fork emitted a
# fresh entropy value and all values are unique.
#
# Usage:
#   tools/java-rootfs-entropy-probe-verify.sh \
#       [--kernel <path>] \
#       [--initramfs <path>] \
#       [--forks N] \
#       [--out <dir>]
#
# Exit codes:
#   0  PASS — every measured fork emitted a unique tag=fork hex value
#   1  FAIL — a fork is missing its marker, or two forks share a value
#   2  bench failed to start (missing kernel, missing initramfs, …)
#
# Prerequisites:
#   - A built kernel at tools/kernel/cache/bzImage-jvm (or --kernel)
#   - A probe initramfs at tools/java-rootfs/cache-entropy-probe/initramfs.cpio.gz
#     (produced by tools/java-rootfs-entropy-probe.sh); or --initramfs
#   - /dev/kvm access

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORKSPACE_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

KERNEL="${WORKSPACE_ROOT}/tools/kernel/cache/bzImage-jvm"
INITRAMFS="${WORKSPACE_ROOT}/tools/java-rootfs/cache-entropy-probe/initramfs.cpio.gz"
FORKS=2
OUT_DIR=""

while [[ $# -gt 0 ]]; do
    case "$1" in
        --kernel)    KERNEL="$2"; shift 2 ;;
        --initramfs) INITRAMFS="$2"; shift 2 ;;
        --forks)     FORKS="$2"; shift 2 ;;
        --out)       OUT_DIR="$2"; shift 2 ;;
        --help|-h)   grep '^#' "$0" | head -24; exit 0 ;;
        *)           echo "unknown flag: $1" >&2; exit 2 ;;
    esac
done

if [[ ! -f "$KERNEL" ]]; then
    echo "✗ kernel not found: $KERNEL" >&2
    exit 2
fi
if [[ ! -f "$INITRAMFS" ]]; then
    echo "✗ probe initramfs not found: $INITRAMFS" >&2
    echo "  build it with: tools/java-rootfs-entropy-probe.sh <probe.jar>" >&2
    exit 2
fi
if [[ -z "$OUT_DIR" ]]; then
    OUT_DIR="$(mktemp -d)"
    trap 'rm -rf "$OUT_DIR"' EXIT
fi
mkdir -p "$OUT_DIR"

echo "➜ [g4-verify] running nanovm-jvm-bench (forks=$FORKS, out=$OUT_DIR)"
# --warmup 0 keeps every fork a measured one (its serial dump lands
# in the output dir). --hold-fork-secs 5 gives Spring Boot enough
# time to reach its /entropy call and print both markers before the
# bench tears the fork down.
set +e
(
    cd "$WORKSPACE_ROOT"
    cargo run --release -p bench --features kvm --bin nanovm-jvm-bench -- \
        --kernel "$KERNEL" \
        --initramfs "$INITRAMFS" \
        --snapshot-at warm \
        --forks "$FORKS" \
        --warmup 0 \
        --hold-fork-secs 5 \
        --serial-dump-dir "$OUT_DIR" \
        > "$OUT_DIR/bench.log" 2>&1
)
rc=$?
set -e
if [[ $rc -ne 0 ]]; then
    echo "✗ [g4-verify] bench exited $rc; see $OUT_DIR/bench.log" >&2
    tail -40 "$OUT_DIR/bench.log" >&2 || true
    exit 2
fi

# Parse serial dumps: the dumps the bench writes are named
# <phase>-<idx>.log. Phase is WARM for --snapshot-at warm.
echo "➜ [g4-verify] parsing serial dumps in $OUT_DIR"
mapfile -t DUMP_FILES < <(find "$OUT_DIR" -maxdepth 1 -name 'WARM-*.log' -o -name 'warm-*.log' | sort)
if [[ ${#DUMP_FILES[@]} -ne $FORKS ]]; then
    echo "✗ [g4-verify] expected $FORKS fork dumps, found ${#DUMP_FILES[@]}" >&2
    ls -la "$OUT_DIR" >&2
    exit 1
fi

fail=0
declare -A SEEN_HEX
for dump in "${DUMP_FILES[@]}"; do
    # One fork emits one or more `tag=fork` lines. Take the first.
    line="$(grep -m1 'NANOVM_ENTROPY_PROBE tag=fork ' "$dump" || true)"
    if [[ -z "$line" ]]; then
        echo "✗ [g4-verify] $(basename "$dump"): no 'tag=fork' marker found" >&2
        fail=1
        continue
    fi
    hex="$(echo "$line" | sed -nE 's/.*hex=([0-9a-fA-F]+).*/\1/p')"
    if [[ ${#hex} -lt 32 ]]; then
        echo "✗ [g4-verify] $(basename "$dump"): malformed hex=<$hex>" >&2
        fail=1
        continue
    fi
    if [[ -n "${SEEN_HEX[$hex]:-}" ]]; then
        echo "✗ [g4-verify] $(basename "$dump"): tag=fork hex matches ${SEEN_HEX[$hex]} — forks share entropy" >&2
        fail=1
        continue
    fi
    SEEN_HEX[$hex]="$(basename "$dump")"
    echo "  $(basename "$dump"): tag=fork hex=${hex:0:16}…"
done

if [[ $fail -ne 0 ]]; then
    echo "✗ [g4-verify] FAIL — see errors above and $OUT_DIR for full logs" >&2
    exit 1
fi

echo "✓ [g4-verify] PASS — $FORKS forks, $FORKS distinct tag=fork values"
