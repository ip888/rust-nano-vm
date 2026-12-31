# Intel capture measurements, 31 December 2026

One i5-5250U (2 cores, 4 threads), 7,835 MiB RAM, 15,673 MiB swap,
Linux 7.2.11-arch1-1, Btrfs, 4 KiB pages. Single 192 MiB KVM guest at a time.
Each warm trial boots a parent, captures it, deletes it, runs three independent
forks to verified results (Go 125, 250, 375 and Rust 112, 124, 136)
and removes guests and snapshot.
[Individual trials](trials.csv) include boot, API, ready, first result and
delete times in µs. Job times are cumulative from each job's start through
the named milestone. Elapsed includes preparation, supervision, sampling and
teardown. The capture API clock excludes boundary sampling.

Median milliseconds over three pairs per fixture (base first, sparse first,
base first). Steady pools jobs two and three. Each cold and native reference
is a single three-job run with the baseline. No tail estimate at this size.

| Fixture | Prepare | Capture API | First fork API | First result | Steady result | Elapsed |
|---|---:|---:|---:|---:|---:|---:|
| Go base |631.169|476.412|39.184|70.640|74.548|3487.039|
| Go sparse |633.252|52.191|38.484|71.393|71.124|3056.717|
| Go cold |686.641|—|—|1786.491|—|6346.338|
| Go native |77.364|—|—|5.113|—|96.151|
| Rust base |380.351|223.302|42.639|112.908|111.042|3115.131|
| Rust sparse |376.361|46.873|39.751|109.988|109.474|2681.623|
| Rust cold |372.595|—|—|1735.988|—|5777.780|
| Rust native |37.009|—|—|1.037|—|46.333|

The dense writer dirtied pages even for zero spans. Skipping zero runs on a
fresh truncated file preserves the 201,330,688-byte logical image and existing
buffered I/O semantics. Median process-tree capture write_bytes fell from
192.05 to 43.34 MiB for Go and 192.09 to 33.51 MiB for Rust. Capture PSS
sample maxima (median KiB) were similar, 86,303 → 85,766 and 72,621 → 72,242.
Go first result rose by 0.753 ms. This workload supports reducing write volume.
It cannot establish crash durability, a general RAM saving or a JVM fix.

[Phase samples](resources.csv) summarize maxima in KiB for tree and worker
PSS/RSS and host Dirty/Writeback, minimum available memory and maximum full
PSI avg10 percentages. Remaining counters are differences across sampled
boundaries (faults, process I/O bytes, host paging in KiB, swap pages and PSI
stall µs). Sampling can miss peaks and race child exit. Host totals include
unrelated activity. Block counts at return are 512-byte units before any
future writeback. Across the 16 exit-zero runs, minimum available was
2,966,656 KiB, maximum memory full avg10 0.01%, no sampled swap-out, no new
OOM kills and cleanup passed. Separate baseline probes sampled guest
MemTotal minus MemAvailable before deletion (Go maximum 25,764 KiB,
Rust 18,504 KiB). Earlier exploratory runs included instrumentation in the
capture interval and are excluded.

## Reproduction

Source baseline `cbb5702f640211e0f3f43f90776a93b5c313cca6`, worker change
`48ce0c5f30abdae7b81b096233778a1cc2f1bf87`, profiler
`5b4b7c3920756993c95682ac9e79256f268c825d`. Use separate clean checkouts,
Rust 1.100.1, Go 1.27.5, one build job and the following release builds.

```sh
cargo build --release --locked --offline -p cli -p control-plane -p nanovm-jailer --bins
CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="-C relocation-model=static" cargo build --release --locked --offline --target x86_64-unknown-linux-musl -p guest-agent --bin nanovm-agent
# Build this last target on each revision
cargo build --release --locked --offline -p nanovm-vmm-child --features kvm,virtio-net-smoltcp
```

Stage absolute runtime directories with bin/{nanovm,nanovm-control-plane,
nanovm-jailer,nanovm-agent,nanovm-vmm-child,kernel,busybox} and SHA256SUMS
inside bin. Use the same trusted baseline components except for the worker.
[Baseline hashes](base.sha256) and [changed hashes](after.sha256) include the
kernel and BusyBox used with rc2. These builds are local candidates.
Use only trusted artifacts and run as a regular user with KVM access.

```sh
mkdir -m 700 "$fixtures"
for app in go rust; do bash tools/demo/apps/static/build.sh "$fixtures/$app" "$app"; done
# Set mode to warm, cold or native, app to go or rust and out to a new absolute path
python3 -B tools/demo/capture_profile.py --pins "$PWD/docs/capture-2026-12-31/fixtures.sha256" \
  --pins-sha256 352e91f358854fdd60243fde72b42726cb8abc6ce15163c032dbb7904bcdbd21 \
  "$mode" "$app" "$runtime" "$fixtures" "$out"
```

Run serially under the [Intel pressure limits](../petclinic-pressure.md).
Use `--guest-sample` separately as the extra guest calls perturb teardown.
