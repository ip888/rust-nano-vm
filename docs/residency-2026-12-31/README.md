# Intel KVM memory and fork trials, 31 December 2026

For this small Java service, compressing the linked JDK reduced the
**whole-trial sampled peak**. It cost time on cold boot and
gave no consistent improvement in fork speed or steady memory. Keep the
ordinary image as the default. Measure with your own classes and heap.

All 72 measured trials completed and cleaned up. [Trial observations](trials.csv),
[168 individual forks](forks.csv) and [native control](native.csv) cover one
Intel i5-5250U (2 cores, 4 threads), Linux 7.2.11-arch1-1, Btrfs, 4096-byte
pages, 7835 MiB RAM and 15673 MiB swap. No host cache flush. Each trial
starts a fresh process and parent, then deletes the parent after capture.
Launch siblings sequentially and keep all of them running together for
300 ms. This measures concurrent residency. It cannot predict simultaneous
request throughput. Times include loopback HTTP, probes and instrumentation.

## What changed

1. Compare main `e03da3ceb69a187ee7d37909ce843456e2246702` with
   `0fe078142ec4f5688d5105f6f73bbdcff6487f87`. Only the production
   worker changed. The x86 loader reads into a buffer of at most 256 KiB
   instead of allocating a second initrd. Both builds already use sparse
   capture and private snapshot mappings. No evidence of a consistent
   whole-run peak reduction or faster JVM capture from the loader.
2. With the second worker fixed, compare two JDK images, freshly paired.
   The application and hook class files compared byte for byte. The linked
   modules file changed. Both runs used one vCPU, 256 MiB guest RAM,
   `-Xms16m -Xmx64m`, three parent requests and two requests per fork.
   No forced collection, heap dump or Native Memory Tracking (NMT).

Medians over three trials per cell. Pair order A/B, B/A, A/B. The
second comparison has its own control. No p95 estimate for these cells.
Each entry below is A → B. PSS is sampled process-tree KiB. Times are ms.

| Comparison | Siblings | Peak PSS | Steady PSS | Capture API | First fork API | First verified result from fork request |
|---|---:|---:|---:|---:|---:|---:|
| Java loader | 1 | 148066 → 148248 | 88168 → 88453 | 97.644 → 116.269 | 94.192 → 108.046 | 123.565 → 139.728 |
| Java loader | 2 | 147535 → 148032 | 95676 → 95419 | 91.310 → 102.289 | 98.802 → 112.655 | 128.045 → 134.118 |
| Java loader | 4 | 147941 → 147661 | 109540 → 109659 | 98.175 → 120.286 | 101.272 → 100.451 | 132.788 → 131.630 |
| Go loader | 4 | 81235 → 79919 | 57748 → 57733 | 45.860 → 42.590 | 40.040 → 38.086 | 63.127 → 61.706 |
| Rust loader | 4 | 70237 → 70374 | 50473 → 50553 | 39.558 → 49.494 | 40.455 → 39.127 | 109.483 → 109.893 |
| Java compact | 1 | 148204 → 135370 | 88014 → 88633 | 108.796 → 106.786 | 114.200 → 114.281 | 144.394 → 144.683 |
| Java compact | 2 | 147882 → 135797 | 95713 → 95743 | 85.927 → 89.182 | 93.210 → 122.846 | 126.927 → 151.873 |
| Java compact | 4 | 147837 → 135905 | 109634 → 111002 | 112.659 → 94.241 | 94.610 → 106.417 | 125.001 → 143.541 |

At four siblings the second comparison reduced median allocated snapshot
bytes from 114954240 to 102338560 at constant logical size 268439552.
Peak process-tree PSS fell by 11932 KiB. Median tree write accounting
fell from 115146752 to 102481920 bytes. Btrfs allocation and buffered
write accounting measure different things. Neither proves stable storage.

| JVM milestone at width four | Ordinary ms | Compact ms |
|---|---:|---:|
| Parent creation through start acknowledgment | 74.929 | 74.202 |
| Through agent clock sync | 1084.247 | 1208.233 |
| Through first correct cold HTTP response | 2608.018 | 2883.740 |
| Two additional requests together | 23.423 | 25.720 |
| Capture start through first correct restored HTTP response | 463.818 | 391.480 |
| Hook wait within first restore | 52.007 | 63.506 |
| First fork request through verified identity, clock and ack | 103.422 | 117.146 |
| Subsequent fork API, median within trial then across trials | 116.834 | 111.555 |
| Second request on first sibling | 16.018 | 11.277 |
| Worker and snapshot deletion | 95.897 | 95.790 |

The capture-to-response interval includes parent deletion, observation
and admission. Do not sum overlapping clocks or independent medians.
Native loopback first response including JVM launch was 347.504 ms
(median of three processes, same normal linked image and heap limits,
no guest or watcher). The service validates a 4096-entry price table
(sum 204546), unique random tokens and counters 1–3 on the seed and
4–5 on each fork. HTTP connections close after each request. Recheck
every sibling's private file, fork ID and ack after the last fork.
This checks identity and state isolation, not statistical entropy quality
or live database reconnection. A hook failure must prevent dispatch.

## Reproduce under supervision

Use an unprivileged, authorized Intel KVM host, private new output
directories, the project pressure supervisor or equivalent external
monitor, and trusted local inputs. No runtime or licensed JDK is included.
The trials serialized heavy work, required at least 1350 MiB available,
4096 MiB free swap, 1750 MiB free disk and full memory PSI avg10 below
1 before admission, plus the full requested guest reservations and
64 MiB per guest against memory and disk. Stop on OOM, PSI over 12,
available RAM below 660 MiB, swap below 2400 MiB or disk below 1200 MiB.
Keep the additional host and cgroup checks. The CLI alone does not
supply the external supervisor. Do not lower thresholds to obtain a row.

Use clean worktrees for the two revisions above, Rust 1.100.1 and
cargo-auditable. Use separate target directories. From the baseline run

```sh
host=x86_64-unknown-linux-gnu
cargo auditable build --offline --release --locked --target "$host" -p control-plane --bin nanovm-control-plane -p cli --bin nanovm
cargo auditable build --offline --release --locked --target "$host" -p nanovm-jailer --bin nanovm-jailer -p nanovm-vmm-child --bin nanovm-vmm-child --features nanovm-vmm-child/production
RUSTFLAGS="-C relocation-model=static" cargo auditable build --offline --release --locked --target x86_64-unknown-linux-musl -p guest-agent --bin nanovm-agent
```

From the loader candidate build the replacement worker with
`cargo auditable build --offline --release --locked --target x86_64-unknown-linux-gnu -p nanovm-vmm-child --bin nanovm-vmm-child --features production`.
Stage the five executables plus the same verified BusyBox and Linux
6.12 kernel in each runtime's `bin`. Compare with [base](base.sha256)
and [streamed](streamed.sha256). Record your own trusted build's
`SHA256SUMS` there. Build paths, toolchains and archive mtimes may change
hashes. Never accept a new digest as verification of a downloaded artifact.

The loader comparison used the harness at
`cae2e041eb1047e16118541ad0098d774ca63147`. The compact comparison used
`5b1e879dd0d630808e19ad41492964b1c0f872e6`. From that checkout, use
absolute paths and a locally authorized, hash-pinned [JDK 21.0.5](https://www.oracle.com/java/technologies/javase/21-0-5-relnotes.html)
(build 21.0.5+9-LTS-239). Compare the [normal](jvm.sha256) and
[compact](compact.sha256) guest inputs and [archive hashes](archives.sha256).
The fixture expects the x86-64 loader under /lib64 and shared libraries
under /usr/lib. Its linked modules are java.base, java.management and
jdk.httpserver. It is a test fixture with an old JDK, unsuitable for
production deployment.

```sh
umask 077
bash tools/demo/apps/jvm/build.sh "$OUT/jvm" "$BASE" "$JDK_TAR"
bash tools/demo/apps/jvm/build.sh "$OUT/compact" "$BASE" "$JDK_TAR" --compact
python3 -B tools/demo/resident.py java "$STREAMED" "$OUT/jvm/guest.cpio.gz" "$OUT/trial" \
  --sha256 "$VERIFIED_ARCHIVE_SHA256" --workers 4 --budget-mib 1280
```

Use a fresh trial path each time. Vary workers over 1, 2, 4 and budget
over 320, 640, 1280 MiB. For Go/Rust use [these fixture inputs](../capture-2026-12-31/fixtures.sha256)
and `tools/demo/static_image.py` with the baseline guest agent and BusyBox.
Pass `go` or `rust` instead of `java`, and 256 MiB per 192 MiB guest.
For the native control launch
`"$OUT/jvm/root/java/bin/java" -Xms16m -Xmx64m -cp "$OUT/jvm/root/classes" Ledger native`
and request / five times on the printed loopback port. Terminate that
process after verification.

## Interpret the data

- Trial prefixes m and r cover the loader comparison. The first attempt at
  four JVM workers refused before boot with 2928 MiB free disk (3030
  required). After cleaning disposable build output, r records the full
  four-worker pairs. Prefixes u and c compare ordinary and compact images.
  An earlier packaging smoke failed before PID 1 because a stored BusyBox
  asset lacked execute bits. The builder now sets modes on both guest
  copies. Failed preparation and preflight attempts are outside timed rows.
- Unless named otherwise, durations are microseconds, guest and host RAM
  fields are KiB, snapshot and JVM byte counts are bytes. Probe is measured
  from parent creation. Go/Rust probe readiness and validate actual work
  on forks. Java's probe includes the first HTTP result. Readiness on
  forks includes identity and clock plus the application probe for Go/Rust
  or matching ack for Java. Fork, ready and first share the fork start.
  Native `since_start_us` includes process creation. All times are wall
  intervals except JVM telemetry such as cumulative JIT milliseconds.
  The hook column uses the worker log restore span,
  `phase=fork_hook_done t_us`, separate from the client report.
- The peak column covers the entire trial. Tree PSS/RSS includes the harness, control plane and descendants. Sample
  every 50 ms plus boundaries, so a brief peak can be missed. Steady is
  the maximum sampled in the hold period. Per-worker PSS, high-water RSS,
  minor/major faults and private dirty pages are snapshots after work and
  during the hold. They include runtime overhead. File PSS is apportioned
  across mappings. Private dirty pages are not an exact CoW count. In the
  ordinary width-four control, the four live VMMs together accounted for
  77289 KiB median PSS, including 28148 KiB anonymous and 49158 KiB file
  PSS (independent medians). The snapshot keeper and supervisor add memory.
- Tree reads/writes are differences from initial counters to sampled maxima.
  Host page I/O counters are system-wide KiB. Swap fields are pages, PSI
  avg10 is a percentage. The original 54 runs had zero observed swap-out.
  The compact two-worker trial c1 saw 86 host pages swapped out. One
  earlier Java trial deferred admission once. No measured OOM increment.
  See [Linux proc](https://docs.kernel.org/6.12/filesystems/proc.html)
  and [pressure metrics](https://docs.kernel.org/6.12/accounting/psi.html).
  Zero JVM columns on other templates mean unavailable.

See [JVM sizing and the next hardware test](jvm.md).

### Static guest packaging

Build under the same supervisor with Go 1.27.5 and Rust 1.100.1.
Choose a new output directory under the private trial root.

```sh
mkdir -m 700 "$OUT/fixtures"
for lang in go rust; do
  bash tools/demo/apps/static/build.sh "$OUT/fixtures/$lang" "$lang"
done
pins="$PWD/docs/capture-2026-12-31/fixtures.sha256"
(cd "$OUT/fixtures" && sha256sum --check --strict "$pins")
PYTHONPATH=tools/demo python3 -B - "$OUT" "$BASE/bin" <<'PY'
from pathlib import Path
import sys
from static_image import pack
out, b = map(Path, sys.argv[1:])
for lang in ("go", "rust"):
    pack(out/"fixtures"/lang/(lang+".json"), b/"nanovm-agent", b/"busybox", out/lang)
PY
```

When replaying the historical harness commit, take the fixture pins from
the main checkout if they are absent there. Record the exact CLI, host,
binary, archive and kernel digests alongside the resulting `report.json`,
`trace.json` and private server log. Never publish raw process logs,
credentials or customer inputs.
