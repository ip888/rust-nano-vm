# Reproducible Java production demo

`run.sh` builds and exercises the production-shaped Spring Boot path:

1. build the pinned JVM-capable Linux kernel;
2. build the pinned Oracle JDK + Spring Petclinic initramfs;
3. build `nanovm-jailer`, the KVM/smoltcp VMM child, and the demo
   binary;
4. boot one VM through `ProcessFleet`;
5. wait for the readiness file, probe Petclinic over a second smoltcp
   port proxy and edit owner 1 in the disposable H2 fixture before capture
6. restore each worker with kernel reseeding and the Java acknowledgment
   gate enabled, then verify HTTP 200 on both endpoints
7. read each fork ID and acknowledgment via vsock, require distinct matching
   IDs and check that every fork inherited the saved owner
8. edit that owner differently on every fork, then verify all changes and
   the unchanged original before teardown

The wrapper enables `--verify-state` for pinned Petclinic. This check writes
to the sample database. Only run it against disposable demo data. The
direct binary always expects the Java hook and only edits data when this
flag is set. Restore, readiness and application times are cumulative from
the start of each restore. The HTTP timers stop at the first bytes of
successful responses from `/nanovm-ready` and `/vets.html`, respectively.
The first URL serves a file created before capture. The second exercises
the JVM. The separate H2 checks are outside the reported HTTP timings.

## Prerequisites

- Linux x86_64 with `/dev/kvm`;
- delegated cgroup v2 `memory` / `cpu` controllers when limits are
  configured (the demo itself requests no caps);
- Docker with `buildx`;
- Rust, `cpio`, `gzip`, and the Linux kernel build toolchain.

Run the complete flow:

```sh
tools/java-demo/run.sh --forks 3
```

Reusable kernel/rootfs build artifacts stay in their existing
`tools/*/cache` directories. VM sockets, per-worker snapshot stores,
workers, snapshots, and temporary proxy listeners are removed on exit.
Set `NANOVM_DEMO_SOCKET_DIR` to use an operator-managed socket
directory; the VM-owned entries are still cleaned by the fleet.

Useful overrides are forwarded to `nanovm-java-demo`, for example:

```sh
tools/java-demo/run.sh --forks 10 --warmup-timeout-secs 300
```

Set `NANOVM_SERIAL_STDERR=1` when diagnosing a guest boot; the worker
will mirror the captured serial stream to stderr without changing the
snapshot or HTTP lifecycle.

This stage does not provide a full Kubernetes operator or a
database-specific integration. Petclinic uses its existing in-guest
H2 fixture; the snapshot/fork primitives remain database-agnostic.

## Diagnose a slow first fork

After building the pinned demo above, run one warm trial from the repository
root on a Linux KVM host with Python 3.11+, procfs pressure metrics and space
on a disk-backed filesystem. Use a new output directory on each run.

```sh
python3 tools/java-demo/measure.py trial-01 --snapshot-parent /var/tmp
```

This runs the release binaries directly with `--verify-state --forks 3`.
It edits the disposable Petclinic database. All three copies stay live
through the final checks. Use `--worker PATH` to vary just the VMM child.
Keep the same demo, jailer, kernel, initramfs and snapshot filesystem.
Compare alternating runs and retain failures. Avoid overlapping builds.

- `trial.json` records argv, input SHA-256 hashes, wall time from launch
  through exit, the demo exit code, any refusal or cancellation and whether
  the trial directories are gone. Outputs may include local paths or guest
  serial data. Review before sharing.
- `demo.log` prefixes stdout lines with seconds since launch. Use the demo's
  own monotonic durations for comparisons. With `NANOVM_TIMING=1`, each
  `snapshot_to_http` starts before capture and ends at the first byte of
  that copy's validated application response. Later copies include earlier
  checks and edits. `snapshot_to_verified` includes final H2 checks.
  `snapshot_to_cleanup` also includes teardown. `boot_to_cleanup` adds
  golden boot, warmup and fixture preparation. Do not sum cumulative times.
- `worker.log` includes serial output, errors and worker phase timings.
  Restore `t_us` is the interval since the preceding mark. `cum_us` is
  cumulative. Reseed and hook intervals are already inside restore.
- `host.jsonl` samples host-wide counters around once a second. Memory
  values are KiB, free disk space is MiB, swap counters are pages, pressure
  totals are microseconds and `avg10` is a percentage. Other applications
  contribute to these counters.

The recorder declines a launch below 2,688 MiB free disk or 1,280 MiB
available RAM, with less than 4 GiB free swap and less than 5 GiB available
RAM, or at 5% full memory pressure over 10 seconds. During a trial it asks
the demo to stop on severe pressure, a new host OOM kill, low space or
after 600 seconds. Cancellation is cooperative. An in-flight snapshot can
finish before cleanup. These safeguards cannot guarantee a safe run on a
busy host. Exit 2 indicates refusal, cancellation or leftover files, and a
normal demo failure propagates its exit code. Inspect `trial.json` and
logs before retrying. Never count a stopped run as a successful sample.

See the [Intel KVM comparison](first-fork.md) for all attempts and inputs.

## Three-copy acceptance through the control plane

After preparing the same Java guest, KVM worker and jailer as above, build
the control plane. Use a fresh output path on a private Linux KVM host.

```sh
cargo build --locked --release -p control-plane --bin nanovm-control-plane
python3 -B tools/java-demo/measure.py /var/tmp/petclinic-api-trial \
  --api-server target/release/nanovm-control-plane
```

The recorder retains its disk, swap, pressure, cancellation and OOM checks.
It starts a private loopback fleet with an ephemeral API token and a
hash-verified `initramfs+fork-hook` template. It checks both HTTP services,
the Java acknowledgments and the owner city before and after three
independent edits. It deletes the snapshot and all four VMs. Keep
`server.log`, `templates.json`, `demo.log`, `worker.log`, `host.jsonl` and
`trial.json` private. Require exit zero, no abort and `clean: true`.

In `demo.log`, the first column measures elapsed seconds from recorder
launch. HTTP lines also show elapsed time from the client's server launch
to the response headers. These include API and probe overhead. For the VMM
restore duration use `span=restore phase=end total_us` in `server.log`.
The client checks and corrects the guest wall clock before probing each
VM. Java may already be running when this happens. Workloads requiring
correct time immediately on boot or resume need a stronger time guarantee.
