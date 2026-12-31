# Intel KVM acceptance on December 29, 2026

**Developer preview.** The Python and Node.js catalogue guests and Spring
Petclinic passed on [f0bdf7aacc8ab103d5966285e988658472c5d613](https://github.com/ip888/rust-nano-vm/commit/f0bdf7aacc8ab103d5966285e988658472c5d613).
The first two Petclinic attempts failed. These individual observations on
one shared laptop establish neither a latency distribution nor a general
speedup. The [earlier Intel record](intel-kvm-acceptance.md) used a different
revision and timing method.

The host was an Intel Core i5-5250U with two cores, four threads and
7,835 MiB RAM running Linux 7.2.11-arch1-1 x86-64, KVM API 12 and Rust
1.100.1. Host binaries came from a clean worktree. The tests reused hashed
kernels and guest archives. The server ran locally with authentication.
Guest boot hashes and signed snapshots are distinct controls. This run
did not enable snapshot signing.

## API and application observations

All entries below are **cumulative seconds from server launch**. HTTP
timestamps include receipt of response headers. The snapshot column
records when the API returned 201. There was no snapshot-only timer.

| Guest and memory | Host build | Start 204 | Parent HTTP 200 | Snapshot 201 | First HTTP 200 per child, in order | Through cleanup |
|---|---|---:|---:|---:|---|---:|
| Python catalogue, 384 MiB | Debug | 1.334 | 4.971 | 7.574 | 8.354, 8.525 | 8.772 |
| Node.js catalogue, 640 MiB | Debug | 4.197 | 7.672 | 13.294 | 13.687, 13.968 | 14.349 |
| Petclinic, 2048 MiB | Release | 1.481 | 66.348 | 85.264 | 91.206, 92.354, 92.790 | 94.840 |

Petclinic readiness returned at 66.327 s for the parent and 90.236,
92.110 and 92.705 s for the three children. About 18.28 s elapsed from
confirming the seeded state to receiving the snapshot response. This
interval includes client work.

## Worker restore durations

These are **individual durations in seconds** from the worker's
`span=restore phase=end` events. They exclude HTTP probes. The catalogue
tests each created two children. Build profiles, guest sizes and workloads
differ, so comparing languages by these numbers would be misleading.

| Workload | First restore | Second | Third |
|---|---:|---:|---:|
| Python | 0.327851 | 0.049683 | — |
| Node.js | 0.232528 | 0.099487 | — |
| Java | 4.661877 | 0.490066 | 0.113473 |

## Correctness and limits

- Both catalogues passed identity, live process, counter isolation and
  teardown checks. A separate JUnit 5 test used the Java SDK and
  Testcontainers driver with two Python copies. The recovery check
  covered volatile guest files and snapshot deletion.
- Each Petclinic child returned a distinct matching Java fork-hook
  acknowledgment. All inherited NanoSeed. Independent H2 edits left the
  parent and three children with NanoSeed, NanoFork1, NanoFork2 and
  NanoFork3 respectively. The recorder observed deletion of four VMs and
  the snapshot, clean scratch space and no new host OOM event.
- The Java client corrected clocks before its probes. Child clocks
  initially lagged by 20, 26 and 26 seconds. Separate timed-agent
  catalogue checks sampled zero whole-second offset after a six-second
  delay. Correct wall time at the first resumed instruction remains unverified.

## All Petclinic attempts

1. The debug server missed its ten-second startup deadline before guest
   creation. The recorder exited 2. Four empty trial directories remained
   and were removed after inspection.
2. The release build reached one restore and acknowledgment. The memory
   pressure guard stopped the trial at full PSI avg10 of 51.65. Exit 2,
   cleanup passed.
3. After other applications closed, the same release binaries and guest
   files passed with the same guards. Exit 0, peak full PSI avg10 of 7.34
   and recorder wall time of 95.564 s, including its own overhead.

## Reproduction

Use a private Linux x86-64 KVM host. Check out the revision above and
follow the [catalogue build and recovery instructions](../tools/demo/README.md)
and [JUnit procedure](../tools/demo/junit.md). Use the [Java guide](java-cold-start-quickstart.md)
to prepare the JDK 21 guest. The API measurement used the
[Petclinic recorder](../tools/demo/petclinic.py), with a fresh output
directory and locally supplied artifact paths.

```sh
python3 -B -u tools/demo/petclinic.py "$work/api" \
  --server "$server" --kernel "$kernel" --archive "$archive" \
  --jailer "$jailer" --worker "$worker"
```

The successful Java run used these SHA-256 digests. Local rebuilds can
produce different artifacts. Record new digests and every attempt separately.

| Artifact | SHA-256 |
|---|---|
| nanovm-control-plane | `2ecd69a79dbb961557d782a49671a91a83a921d265c278206b068fe6af628c2a` |
| nanovm-jailer | `61666fd08c2c6fe15d8e551cbb6d08db9117852fb2c9c017d1e0573281088f87` |
| nanovm-vmm-child | `5b83cc759d168a5088ff61ad15bd26436881762414d8108fd96c7ab606451651` |
| bzImage | `3f478163f19deba64345d58ca3d8767b915341f9b2d0423fbd371f088761001e` |
| initramfs.cpio.gz | `28ba05841e0e9d08b1701d1341bec698c3804f52dc054bd1e08c4acdcf57f7e7` |
