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
#       [--out <dir>] \
#       [--skip-bench [--golden-log <path>]]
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
#
# --skip-bench parses an existing --out directory (warm-*.log files)
# without running the bench. Used by the /dev/kvm-free test harness
# at tools/tests/java-rootfs-entropy-probe-verify-test.sh.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORKSPACE_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

KERNEL="${WORKSPACE_ROOT}/tools/kernel/cache/bzImage-jvm"
INITRAMFS="${WORKSPACE_ROOT}/tools/java-rootfs/cache-entropy-probe/initramfs.cpio.gz"
FORKS=2
OUT_DIR=""
SKIP_BENCH=0
GOLDEN_LOG=""

while [[ $# -gt 0 ]]; do
    case "$1" in
        --kernel)     KERNEL="$2"; shift 2 ;;
        --initramfs)  INITRAMFS="$2"; shift 2 ;;
        --forks)      FORKS="$2"; shift 2 ;;
        --out)        OUT_DIR="$2"; shift 2 ;;
        --golden-log) GOLDEN_LOG="$2"; shift 2 ;;
        --skip-bench) SKIP_BENCH=1; shift ;;
        --help|-h)    grep '^#' "$0" | head -28; exit 0 ;;
        *)            echo "unknown flag: $1" >&2; exit 2 ;;
    esac
done

if [[ ! "$FORKS" =~ ^([2-9]|[1-9][0-9]+)$ ]]; then
    echo "expected at least two forks" >&2
    exit 2
fi
if [[ -n "$GOLDEN_LOG" && $SKIP_BENCH -ne 1 ]]; then
    echo "--golden-log is for replay only" >&2
    exit 2
fi

if [[ -z "$OUT_DIR" ]]; then
    OUT_DIR="$(mktemp -d)"
    trap 'rm -rf "$OUT_DIR"' EXIT
fi
mkdir -p "$OUT_DIR"

if [[ $SKIP_BENCH -eq 0 ]]; then
    if [[ -e "$OUT_DIR/bench.log" ]] || compgen -G "$OUT_DIR/warm-*.log" >/dev/null; then
        echo "use a new output directory for each live trial" >&2
        exit 2
    fi
    if [[ ! -f "$KERNEL" ]]; then
        echo "✗ kernel not found: $KERNEL" >&2
        exit 2
    fi
    if [[ ! -f "$INITRAMFS" ]]; then
        echo "✗ probe initramfs not found: $INITRAMFS" >&2
        echo "  build it with: tools/java-rootfs-entropy-probe.sh <probe.jar>" >&2
        exit 2
    fi
fi

if [[ $SKIP_BENCH -eq 0 ]]; then
    echo "➜ [g4-verify] running nanovm-jvm-bench (forks=$FORKS, out=$OUT_DIR)"
    # --warmup 0 keeps every fork a measured one (its serial dump
    # lands in the output dir). --hold-fork-secs 5 gives Spring Boot
    # enough time to reach its /entropy call and print both markers
    # before the bench tears the fork down. jvm_bench writes
    # warm-<i>.log AFTER the hold (crates/bench/src/bin/jvm_bench.rs,
    # around line 465), so the dump captures the probe lines.
    set +e
    (
        cd "$WORKSPACE_ROOT"
        # The bench log merges stdout and stderr. Serial already goes to stdout.
        unset NANOVM_SERIAL_STDERR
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
else
    echo "➜ [g4-verify] --skip-bench: parsing existing dumps in $OUT_DIR"
fi

# Child serial buffers can start at restore, so read the original JVM
# samples from the bench transcript. Older fixtures embed them in each dump.
python3 -I "$SCRIPT_DIR/java-demo/verify_warm.py" "$OUT_DIR" "$FORKS" "$GOLDEN_LOG"

# Surface any WARN/ERROR the bench emitted even on PASS, so a flaky
# run doesn't get silently buried. Guarded on bench.log's presence
# so --skip-bench (which does not run the bench) does not trip.
if [[ -f "$OUT_DIR/bench.log" ]] && \
   grep -nE 'WARN|ERROR|warning:' "$OUT_DIR/bench.log" >/dev/null 2>&1; then
    echo "  [g4-verify] bench.log has WARN/ERROR lines (may be unrelated):"
    grep -m5 -nE 'WARN|ERROR|warning:' "$OUT_DIR/bench.log" | sed 's/^/    /'
fi

echo "✓ [g4-verify] PASS — $FORKS distinct IDs and fresh samples from both providers"
