#!/usr/bin/env bash
# /dev/kvm-free test harness for tools/java-rootfs-entropy-probe-verify.sh.
#
# Builds synthetic warm-*.log fixtures that match the format
# dump_serial writes (crates/bench/src/bin/jvm_bench.rs) after the
# jvm_bench "dump-after-hold" fix, then runs the verifier with
# --skip-bench on each fixture and asserts the expected exit code.
#
# Covers:
#   - PASS: two forks, each with its own fresh sha1prng hex that
#     differs from the initial bytes.
#   - FAIL: two forks share the same sha1prng hex (fork hook silent
#     regression — ForkListener reseeded both with the same value).
#   - FAIL: a fork's sha1prng hex equals its initial bytes
#     (ForkListener never fired).
#   - FAIL: a fork log is missing its tag=fork marker (dump cut off
#     before the probe got to print).
#   - FAIL: wrong number of dump files.
#
# Exit 0: all cases match their expected verifier outcome.
# Exit 1: a case diverged; the offending block's expected vs actual
# exit codes are printed above.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
VERIFY="${REPO_ROOT}/tools/java-rootfs-entropy-probe-verify.sh"

if [[ ! -x "$VERIFY" ]]; then
    echo "✗ verifier not executable: $VERIFY" >&2
    exit 1
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# dump format mirrors jvm_bench::dump_serial's output: it is the raw
# bytes the KVM VM emitted on ttyS0, so the lines the probe prints
# through System.out land verbatim. The verifier only cares about
# the four NANOVM_ENTROPY_PROBE markers; other noise is ignored.
mk_log() {
    local path="$1" initial_hex="$2" fork_hex="$3" skip_fork_line="${4:-0}"
    local id default_sample
    printf -v id 'nanovm-fork-%032d' 1
    printf -v default_sample '%064d' 1
    if [[ "$path" == */warm-1.log ]]; then
        printf -v id 'nanovm-fork-%032d' 2
        printf -v default_sample '%064d' 2
    fi
    {
        echo "[    0.000000] Linux version …"
        echo "nanovm-agent: ready"
        echo "fork_id updated"
        echo "NANOVM_ENTROPY_PROBE tag=initial provider=sha1prng hex=${initial_hex}"
        echo "NANOVM_ENTROPY_PROBE tag=initial provider=default hex=0000000000000000000000000000000000000000000000000000000000000000"
        if [[ "$skip_fork_line" -eq 0 ]]; then
            echo "NANOVM_ENTROPY_PROBE tag=fork=${id} provider=sha1prng hex=${fork_hex}"
            echo "NANOVM_ENTROPY_PROBE tag=fork=${id} provider=default hex=${default_sample}"
        fi
    } > "$path"
}

run_case() {
    local name="$1" out_dir="$2" expected_rc="$3"
    local actual_rc=0
    "$VERIFY" --skip-bench --out "$out_dir" --forks "${4:-2}" \
        > "$out_dir/verify.stdout" 2> "$out_dir/verify.stderr" || actual_rc=$?
    if [[ "$actual_rc" -ne "$expected_rc" ]]; then
        echo "✗ [test] $name: expected exit $expected_rc, got $actual_rc" >&2
        echo "  --- stderr ---" >&2
        sed 's/^/  /' "$out_dir/verify.stderr" >&2
        echo "  --- stdout ---" >&2
        sed 's/^/  /' "$out_dir/verify.stdout" >&2
        return 1
    fi
    echo "  ✓ $name (rc=$actual_rc as expected)"
}

echo "➜ [test] PASS case: two forks, unique sha1prng hex"
PASS_DIR="$TMP/pass"; mkdir -p "$PASS_DIR"
mk_log "$PASS_DIR/warm-0.log" \
    "f77d46b695a1a1fdf77d46b695a1a1fdf77d46b695a1a1fdf77d46b695a1a1fd" \
    "a41307232a3e72d4a41307232a3e72d4a41307232a3e72d4a41307232a3e72d4"
mk_log "$PASS_DIR/warm-1.log" \
    "f77d46b695a1a1fdf77d46b695a1a1fdf77d46b695a1a1fdf77d46b695a1a1fd" \
    "7631ba42294bef027631ba42294bef027631ba42294bef027631ba42294bef02"
run_case "PASS: distinct fork hex, different from initial" "$PASS_DIR" 0 || exit 1

echo "➜ [test] FAIL case: shared fork hex (two forks got identical reseed)"
SHARE_DIR="$TMP/fail-shared"; mkdir -p "$SHARE_DIR"
mk_log "$SHARE_DIR/warm-0.log" \
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" \
    "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
mk_log "$SHARE_DIR/warm-1.log" \
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" \
    "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
run_case "FAIL: shared sha1prng hex across forks" "$SHARE_DIR" 1 || exit 1

echo "➜ [test] FAIL case: fork hex equals its initial hex (ForkListener never fired)"
IDLE_DIR="$TMP/fail-idle"; mkdir -p "$IDLE_DIR"
mk_log "$IDLE_DIR/warm-0.log" \
    "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd" \
    "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"
mk_log "$IDLE_DIR/warm-1.log" \
    "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd" \
    "9999999999999999999999999999999999999999999999999999999999999999"
run_case "FAIL: fork hex equals initial hex in one dump" "$IDLE_DIR" 1 || exit 1

echo "➜ [test] FAIL case: dump missing tag=fork marker (dump cut off)"
CUT_DIR="$TMP/fail-cut"; mkdir -p "$CUT_DIR"
mk_log "$CUT_DIR/warm-0.log" \
    "1111111111111111111111111111111111111111111111111111111111111111" \
    "" \
    1  # skip the fork line → mimics the pre-fix "dump before hold" bug
mk_log "$CUT_DIR/warm-1.log" \
    "2222222222222222222222222222222222222222222222222222222222222222" \
    "3333333333333333333333333333333333333333333333333333333333333333"
run_case "FAIL: one dump has no tag=fork marker" "$CUT_DIR" 1 || exit 1

echo "➜ [test] FAIL case: wrong number of dump files"
COUNT_DIR="$TMP/fail-count"; mkdir -p "$COUNT_DIR"
mk_log "$COUNT_DIR/warm-0.log" \
    "4444444444444444444444444444444444444444444444444444444444444444" \
    "5555555555555555555555555555555555555555555555555555555555555555"
# No warm-1.log on purpose.
run_case "FAIL: only one dump found when two were expected" "$COUNT_DIR" 1 || exit 1

# Change just one condition from a valid pair for each negative case.
bad_pair() {
    local dir="$TMP/$1"
    mkdir "$dir"
    cp "$PASS_DIR"/warm-*.log "$dir/"
    sed -i "$2" "$dir/warm-1.log"
    run_case "$1" "$dir" 1
}
bad_pair truncated-tag '$aNANOVM_ENTROPY_PROBE tag=fork'
bad_pair unknown-tag '$aNANOVM_ENTROPY_PROBE tag=unexpected provider=default'
bad_pair no-tag '$aNANOVM_ENTROPY_PROBE'
bad_pair short-sample '/tag=fork=.*provider=sha1prng/s/hex=.*/hex=deadbeef/'
bad_pair missing-initial '/tag=initial/d'
bad_pair repeated-id 's/0002 provider/0001 provider/g'
bad_pair mixed-ids '/provider=default/s/0002 provider/0001 provider/'
bad_pair repeated-default '/tag=fork=.*provider=default/s/2$/1/'
bad_pair missing-default '/tag=fork=.*provider=default/d'
bad_pair duplicate-sample '/tag=fork=.*sha1prng/p'
bad_pair inconsistent-baseline '/tag=initial.*provider=sha1prng/s/hex=f/hex=e/'
mkdir "$TMP/empty"
run_case "empty comparison" "$TMP/empty" 2 0
run_case "one fork" "$COUNT_DIR" 2 1
run_case "non-numeric count" "$TMP/empty" 2 invalid

# Real child buffers start at restore. Only the parent log has initial values.
mkdir "$TMP/replay"
grep 'tag=initial' "$PASS_DIR/warm-0.log" > "$TMP/replay/bench.log"
for i in 0 1; do
    grep 'tag=fork=' "$PASS_DIR/warm-$i.log" > "$TMP/replay/warm-$i.log"
done
run_case "separate parent transcript" "$TMP/replay" 0
# Exercise the live invocation with a stub bench and inherited serial mirroring.
mkdir "$TMP/bin"
cat > "$TMP/bin/cargo" <<'SH'
#!/bin/bash
set -eu
[[ -z ${NANOVM_SERIAL_STDERR:-} ]]
cp "$REPLAY"/warm-*.log "${!#}/"
cat "$REPLAY/bench.log"
SH
chmod +x "$TMP/bin/cargo"
NANOVM_SERIAL_STDERR=1 REPLAY="$TMP/replay" PATH="$TMP/bin:$PATH" \
    "$VERIFY" --kernel "$VERIFY" --initramfs "$VERIFY" --forks 2 --out "$TMP/live"
echo "✓ [test] all probe verifier cases passed"
