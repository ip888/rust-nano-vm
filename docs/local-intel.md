# Local CLI on Intel KVM

30 December 2026. One developer preview trial of the public
[Linux x86-64 archive](https://github.com/ip888/rust-nano-vm/releases/tag/v0.0.4-rc2)
at [`4ac3bf8`](https://github.com/ip888/rust-nano-vm/commit/4ac3bf89feb1764d017c47f52a54ab2ad143e2a9).
Archive SHA-256 `4beddae9f9b4b9a737b038d5d4bcd77534baca3b2d778575753bbafc7c65d7b6`.

## First job from the public download

We ran the [README commands](../README.md#quick-start-from-the-linux-download)
from an empty directory with a fresh home and only `/usr/bin:/bin` on PATH.
No repository files, local builds, credentials or container engine were
needed for the included sample. The bundle was verified before extraction
and checked again against its file manifest. Setup downloaded BusyBox for
the guest and verified the package and executable. The command block exited
0 in **4.658 s**, including downloads, checks, preparation, one job and
teardown on this connection. Download speed and host load vary.

The host was an Intel Core i5-5250U, two cores, four threads, 7,835 MiB RAM,
Linux 7.2.11-arch1-1 x86-64, glibc 2.44, KVM API 12. We ran as a regular user.
The highest required glibc symbol version in the four host binaries was
2.34. The control plane also referenced optional 2.39 symbols.
The doctor warned about a world-writable KVM device and reported no visible
cgroup memory ceiling. We changed no host settings. The private runner
monitored available RAM, disk, memory pressure and the host OOM counter.

| Included Rust worker, one child | Milliseconds |
|---|---:|
| Parent creation through readiness and checks | 1692.684 |
| Snapshot request | 668.762 |
| Fork API response | 111.046 |
| Child ready | 137.109 |
| First checked result | 140.473 |

The last three clocks start at the same fork request. They overlap.
The guest returned the inherited fixture, a fresh identity and a counter
of one. The client checked the acknowledgment, result and cleanup.

## Reuse and cancellation

A separate [foreground session](local.md#reuse-a-snapshot) used `prepare`,
`snapshot`, `scale`, `scale --workers 2`, `status` and `stop`. One snapshot
served three distinct fork IDs. Rows are in submission order. A worker
limit does not establish simultaneous CPU execution.

| Batch | Worker | Fork API (ms) | Ready (ms) | Result (ms) | Counter |
|---:|---:|---:|---:|---:|---:|
| 1 | 1 | 39.528 | 54.644 | 59.881 | 1 |
| 2 | 1 | 37.269 | 53.034 | 108.129 | 1 |
| 2 | 2 | 72.972 | 87.938 | 143.023 | 1 |

Status showed three forks, zero live guests and one reusable snapshot.
Stop removed it. EOF also cleaned up. Separate tests interrupted active
two-worker batches with SIGINT and SIGTERM. The sessions exited nonzero
as expected. No new private session directories or open KVM handles
remained after these tests.

A 10-worker request failed before dispatch. A dynamic ELF failed validation.
A wrong readiness port failed before snapshot. Independent tests used
two externally supplied static Go workloads. `./nanovm local run --binary ./my-server`
verified HTTP 200 with the body `ready` on port 8080. A separate manifest
run of the [Go fixture](../tools/demo/apps/static/service.go) returned
HTTP 200 twice with the expected fixture and initial counters. These
prebuilt inputs were supplied separately. Custom app probes establish
readiness only. This sample cannot establish production isolation or
performance on other machines.
