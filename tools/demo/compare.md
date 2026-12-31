# Compare isolated Python catalogue cases on KVM

Prepare the [Python image and binaries](README.md) once. Use a private,
quiet Linux KVM host and fresh output directories. Run the series
sequentially to avoid competing VMs. The second run reverses the starting
order at each batch size.

```sh
set -eu
compare_catalogue() {
  python3 tools/demo/compare.py "$@" \
    --kernel tools/kernel/cache/bzImage-jvm --archive "$work/python.cpio.gz" \
    --server target/release/nanovm-control-plane \
    --worker target/release/nanovm-vmm-child --jailer target/release/nanovm-jailer
}
compare_catalogue "$work/first"
compare_catalogue "$work/reversed" --snapshot-first
```

Each series runs independent batches of one, two and four sequential
cases. Both paths use the same prebuilt archive, private running server
and 384 MiB guests. The baseline boots a fresh VM per case. The snapshot
path warms a fresh seed for each batch, captures the VM, removes the seed,
and restores one guest per case. The seed's first HTTP request must be
inherited. Both paths run the same two HTTP requests expecting request
counts two and three, verify application content and fresh tokens, then
delete the VM. Restores must also have distinct fork IDs. Batch cleanup
includes snapshot deletion and inventory checks.

Keep the console log, template hashes and host configuration with each
`trials.json`. The runner writes this file only after successful checks
and private server shutdown. Use `nanovm analyze "$work/first/trials.json"`
and report the reversed series separately with the same command.
All recorded times are wall-clock microseconds. The comparison excludes
the common image build and server launch and shutdown. It includes boot,
clock correction, readiness and warmup, snapshot, actual requests and
teardown for the relevant path. Do not add VMM spans to these totals.

This baseline models one fresh VM per case. It cannot predict results for
parallel tests, shared fixtures with state reset, another application or
another isolation technology. Measure those alternatives directly before
drawing conclusions about a CI suite.
