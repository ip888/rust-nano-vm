# Mixed queue on one Intel laptop, 30 December 2026

On this host the two snapshots cost enough to make cold KVM faster for
eight jobs at width four. With 50 jobs at the same width, warm KVM finished
in 8.746 s and cold KVM in 26.931 s, including setup and cleanup. Native
processes finished fastest and provide no guest kernel isolation. These
are measurements of two trusted examples on one laptop. They cannot
predict performance on other hosts or production applications.

## Three eight-job batches per cell

Each row covers 24 completed requests. Rates use all three wall times
combined. Latencies in ms are nearest-rank values across individual
successful jobs. Ready and first valid result are cumulative from the
individual start, excluding admission, prior retries and queueing.
The KVM limit is a cap. Peak is the maximum guest count observed.

| Mode | Limit | Peak | Ready p50 | Result p50 | Result p95 | Jobs/s | With preparation | Peak sampled PSS MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Warm | 1 | 1 | 50.962 | 64.045 | 108.922 | 1.489 | 1.058 | 182.1 |
| Warm | 2 | 2 | 73.172 | 90.024 | 177.961 | 1.539 | 1.086 | 182.5 |
| Warm | 4 | 3 | 155.142 | 174.180 | 324.279 | 1.537 | 1.087 | 182.5 |
| Cold | 1 | 1 | 1723.899 | 1765.245 | 1790.354 | 0.552 | 0.475 | 184.2 |
| Cold | 2 | 2 | 1793.642 | 1820.054 | 2048.874 | 1.036 | 0.815 | 196.8 |
| Cold | 4 | 4 | 2129.306 | 2144.408 | 2323.684 | 1.700 | 1.184 | 198.6 |
| Native | 1 | 0 | 1.578 | 1.684 | 5.958 | 308.456 | 3.421 | 195.8 |
| Native | 2 | 0 | 1.556 | 1.720 | 6.589 | 489.027 | 5.966 | 199.0 |
| Native | 4 | 0 | 4.662 | 5.383 | 7.504 | 518.594 | 6.126 | 197.9 |

The first warm attempt stopped on host memory pressure. A background
browser was closed and the cell repeated. No retries occurred inside the
27 successful batches. PSS samples cover the command and descendants
roughly every 200 ms including preparation and compilation. They can miss
short peaks and exclude unrelated host processes and kernel allocations.
The JSON also records minimum available RAM in MiB and maximum full memory
PSI avg10. Do not use sampled PSS to size a guest or host.

## One 50-job batch per mode at width four

| Mode | Peak | Retries | Result p50/p95 ms | Setup s | Run s | Cleanup s | Total s | Including preparation s |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Warm | 4 | 1 | 178.185 / 356.101 | 4.308390 | 4.356159 | 0.081078 | 8.745627 | 10.888661 |
| Cold | 4 | 0 | 2032.568 / 2325.586 | 0.215368 | 26.706259 | 0.009636 | 26.931263 | 28.988856 |
| Native | 0 | 0 | 3.320 / 7.876 | 0.000003 | 0.074307 | 0.000007 | 0.074317 | 1.474772 |

Warm job 30 received a quota refusal (HTTP 429) and succeeded on its
second attempt. This delay counts toward wall time. The first Go parent
took 1767.122 ms and its snapshot 201.941 ms. The Rust parent took
1705.335 ms and its snapshot 304.085 ms. Individual fork API, readiness,
result and teardown times are in warm50.json. Concurrent jobs can finish
out of submission order. Native Go uses loopback HTTP and Rust uses stdio.

## Reproduce

Run `python3 -IB docs/mixed-intel-rc2/check.py` to check all 366 totals
and compare the recorded guest hashes, then print the rates and latencies.
The rates include setup, execution, retries and teardown. The second
rate includes preparation as well. See [the workload guide](../mixed-workloads.md)
for the safety checks, definitions and tool prerequisites.

The run used source d871dfcd8ad301c141ff42fdc7d39bb6d1626508, Intel
i5-5250U (2 cores, 4 threads), 7835 MiB RAM, Linux 7.2.11-arch1-1, KVM API
12, Python 3.15.2, Rust 1.100.1 and Go 1.27.5. Each guest had 192 MiB and one vCPU.
Use the verified x86-64 Linux v0.0.4-rc2 archive with SHA-256
`4beddae9f9b4b9a737b038d5d4bcd77534baca3b2d778575753bbafc7c65d7b6`.
Follow [local setup](../local.md) and set `pkg` to the unpacked directory
after setup. Run as an unprivileged user in a trusted checkout. Monitor
memory and pressure independently and stop if capacity is insufficient.

```bash
set -euo pipefail
umask 077
work=$(mktemp -d /var/tmp/mix.XXXXXXXX)
mkdir -p "$work/runtime/bin"
cp "$pkg"/{nanovm,nanovm-control-plane,nanovm-jailer,nanovm-vmm-child} "$work/runtime/bin"
cp "$pkg"/guest/{kernel,busybox,nanovm-agent} "$work/runtime/bin"
cp docs/mixed-intel-rc2/runtime.sha256 "$work/runtime/bin/SHA256SUMS"
(cd "$work/runtime/bin" && sha256sum -c SHA256SUMS)
printf '%s\n' '{"templates":["go","rust"],"count":8}' >"$work/eight.json"
export GOFLAGS=-p=1 GOMAXPROCS=1 CARGO_BUILD_JOBS=1
batch() {
  python3 -B tools/demo/mixed.py "$1" "$work/$2" --workers "$3" \
    --runtime "$work/runtime" --manifest "$4"
}
for r in 1 2 3; do
  case "$r" in
    1) widths="1 2 4"; modes="native warm cold" ;;
    2) widths="2 4 1"; modes="cold native warm" ;;
    3) widths="4 1 2"; modes="warm cold native" ;;
  esac
  for w in $widths; do
    for mode in $modes; do
      batch "$mode" "mix-$r-$w-$mode" "$w" "$work/eight.json"
    done
  done
done
for mode in warm native cold; do
  batch "$mode" "${mode}50" 4 tools/demo/mixed.json
done
```

Retain summary.json for each run. Private work directories may contain
host logs, local credentials and guest state. Keep them off public branches.
