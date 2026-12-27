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
#       [--skip-bench]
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

while [[ $# -gt 0 ]]; do
    case "$1" in
        --kernel)     KERNEL="$2"; shift 2 ;;
        --initramfs)  INITRAMFS="$2"; shift 2 ;;
        --forks)      FORKS="$2"; shift 2 ;;
        --out)        OUT_DIR="$2"; shift 2 ;;
        --skip-bench) SKIP_BENCH=1; shift ;;
        --help|-h)    grep '^#' "$0" | head -28; exit 0 ;;
        *)            echo "unknown flag: $1" >&2; exit 2 ;;
    esac
done

if [[ -z "$OUT_DIR" ]]; then
    OUT_DIR="$(mktemp -d)"
    trap 'rm -rf "$OUT_DIR"' EXIT
fi
mkdir -p "$OUT_DIR"

if [[ $SKIP_BENCH -eq 0 ]]; then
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

# Parse serial dumps: the dumps `nanovm-jvm-bench --serial-dump-dir`
# writes are named `<phase>-<idx>.log`. `dump_serial` lowercases the
# phase label (crates/bench/src/bin/jvm_bench.rs), so `--snapshot-at
# warm` gives us `warm-*.log`.
echo "➜ [g4-verify] parsing serial dumps in $OUT_DIR"
mapfile -t DUMP_FILES < <(find "$OUT_DIR" -maxdepth 1 -name 'warm-*.log' | sort)
if [[ ${#DUMP_FILES[@]} -ne $FORKS ]]; then
    echo "✗ [g4-verify] expected $FORKS fork dumps, found ${#DUMP_FILES[@]}" >&2
    if [[ $SKIP_BENCH -eq 1 ]]; then
        echo "  --skip-bench only parses existing warm-*.log fixtures;" >&2
        echo "  drop them into $OUT_DIR first, or omit --skip-bench to run the bench." >&2
    fi
    ls -la "$OUT_DIR" >&2
    exit 1
fi

# The probe emits two `tag=fork=<id>` lines per event — one for each
# provider. We pin on `provider=sha1prng` because SHA1PRNG is the
# provider the per-fork reseed actually swaps (SecureRandomReseeder
# replaces the SHA1PRNG instance on every fork). The `default`
# provider on Linux is NativePRNG, which reads /dev/urandom on each
# nextBytes call and would show "fresh" bytes even if the fork hook
# were silently broken. Grepping for sha1prng is the real proof.
fail=0
declare -A SEEN_HEX
for dump in "${DUMP_FILES[@]}"; do
    line="$(grep -m1 'NANOVM_ENTROPY_PROBE tag=fork=.* provider=sha1prng' "$dump" || true)"
    if [[ -z "$line" ]]; then
        echo "✗ [g4-verify] $(basename "$dump"): no 'tag=fork=... provider=sha1prng' marker found" >&2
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
        echo "✗ [g4-verify] $(basename "$dump"): sha1prng hex matches ${SEEN_HEX[$hex]} — forks share entropy" >&2
        fail=1
        continue
    fi
    SEEN_HEX[$hex]="$(basename "$dump")"
    echo "  $(basename "$dump"): sha1prng hex=${hex:0:16}…"
done

# Also check that the sha1prng bytes a fork prints are DIFFERENT from
# the `tag=initial provider=sha1prng` line the same dump holds (the
# bytes the probe saw before the first fork event). Catches a
# regression where the ForkListener never fires — the fork-side
# bytes would equal the initial bytes rather than share across
# forks.
for dump in "${DUMP_FILES[@]}"; do
    initial="$(grep -m1 'NANOVM_ENTROPY_PROBE tag=initial provider=sha1prng' "$dump" || true)"
    fork_line="$(grep -m1 'NANOVM_ENTROPY_PROBE tag=fork=.* provider=sha1prng' "$dump" || true)"
    if [[ -z "$initial" || -z "$fork_line" ]]; then
        continue  # already reported above
    fi
    i_hex="$(echo "$initial"   | sed -nE 's/.*hex=([0-9a-fA-F]+).*/\1/p')"
    f_hex="$(echo "$fork_line" | sed -nE 's/.*hex=([0-9a-fA-F]+).*/\1/p')"
    if [[ "$i_hex" == "$f_hex" ]]; then
        echo "✗ [g4-verify] $(basename "$dump"): sha1prng hex equals the pre-fork value — ForkListener did not fire" >&2
        fail=1
    fi
done

# Surface any WARN/ERROR the bench emitted even on PASS, so a flaky
# run doesn't get silently buried. Guarded on bench.log's presence
# so --skip-bench (which does not run the bench) does not trip.
if [[ -f "$OUT_DIR/bench.log" ]] && \
   grep -nE 'WARN|ERROR|warning:' "$OUT_DIR/bench.log" >/dev/null 2>&1; then
    echo "  [g4-verify] bench.log has WARN/ERROR lines (may be unrelated):"
    grep -nE 'WARN|ERROR|warning:' "$OUT_DIR/bench.log" | head -5 | sed 's/^/    /'
fi

if [[ $fail -ne 0 ]]; then
    echo "✗ [g4-verify] FAIL — see errors above and $OUT_DIR for full logs" >&2
    exit 1
fi

echo "✓ [g4-verify] PASS — $FORKS forks, $FORKS distinct tag=fork values"
