# Concepts

## The pitch in one paragraph

A microVM engine that takes a snapshot of a **fully booted and warmed**
guest — kernel, userspace, JVM heap after JIT — and forks new copies in
milliseconds using `MAP_PRIVATE` copy-on-write memory. The snapshot
format is the hypervisor's own; the primitives are DB-agnostic and
JDK-vendor-agnostic.

## Layering

```
┌───────────────────────────────────────────────────────────────┐
│  Clients                                                      │
│  ────────────────────────────────────────────────────         │
│  nanovm CLI  •  control-plane (axum REST / OpenAPI)           │
│  Java SDK    •  Testcontainers driver                         │
└───────────────────────┬───────────────────────────────────────┘
                        │ agent-sandbox-proto (serde / JSON-RPC)
                        ▼
┌───────────────────────────────────────────────────────────────┐
│  vm-core :: trait Hypervisor                                  │
│  ────────────────────────────────────────────────────         │
│  create_vm / start / stop / state / snapshot /                │
│  restore / destroy                                            │
└───────────────────────┬───────────────────────────────────────┘
                        │
                        ▼
      ┌─────────────────┬─────────────────┐
      │ vm-kvm (real)   │ vm-mock         │
      └─────────────────┴─────────────────┘
```

The authoritative layering lives in
[`docs/architecture.md`](https://github.com/ip888/Rust-nano-vm/blob/main/docs/architecture.md)
in the repo.

## Workspace crates

| Crate | Role |
|---|---|
| `vm-core` | `Hypervisor` trait, geometry types, errors |
| `vm-kvm` | Real KVM backend — ioctl wrappers, boot, snapshot, restore |
| `vm-mock` | In-process mock backend (used for CI, unit tests, and this quickstart) |
| `vmm-ipc` | Host⇄guest-agent IPC transport |
| `snapshot` | On-disk snapshot manifest and memory representation |
| `nanovm-vmm-child` | The jailed VMM child process for the fleet backend |
| `nanovm-jailer` | Seccomp + namespaces + capability drop for the VMM child |
| `nanovm-fleet` | Multi-tenant process-fleet front-end over `nanovm-jailer` |
| `control-plane` | axum HTTP server exposing `/v1/*`; also hosts the OpenAPI document |
| `cli` | The `nanovm` command-line driver |
| `guest-agent` | Static musl PID 1 inside the guest; serves exec and copy |
| `virtio-net`, `virtio-fs`, `virtio-queue`, `virtio-vsock` | Device model |
| `bench`, `api-bench` | Benchmark harnesses |
| `nanovm-operator` | Kubernetes operator — lives in sibling repo [ip888/rust-nano-vm-k8s](https://github.com/ip888/rust-nano-vm-k8s), see [Operator guide](operator-guide.md) |

## The two backends

The workspace builds green without `/dev/kvm`. The `kvm` feature stays
opt-in so portable CI works on hosted runners, and the control plane
picks a backend at startup through `NANOVM_BACKEND`:

- `mock` — in-process `MockHypervisor`. Default. No KVM needed.
- `fleet` — process-fleet via `nanovm-jailer` over the real
  `vm-kvm` backend. Needs `/dev/kvm` on the host.

New integration tests under `crates/vm-kvm/tests/*_boot.rs` follow a
skip-when-fixtures-missing pattern so they are harmless on hosts
without KVM.

## Snapshot lifecycle

1. **Boot** a guest from a kernel/rootfs image (or let the control
   plane pick its server defaults).
2. **Warm** it — run the JVM, warm the JIT, prime the ApplicationContext.
3. **Snapshot** via `POST /v1/vms/:id/snapshot` or
   `nanovm snapshot vm-<id> --to <dir>`.
4. **Fork** via `POST /v1/snapshots/:id/fork` or
   `nanovm fork snap-<id> --count N`.
5. **Restore** a single instance via `POST /v1/snapshots/:id/restore`
   or `nanovm run --snapshot-dir <dir>`.

Fork and restore are the millisecond-latency hot paths. Cold boot is
the slow path and is only paid once per snapshot generation.

## What this project is not

- Not a container runtime. There is no OCI, no image pull, no registry.
- Not a per-database product. Your database is wherever it already lives.
- Not a managed service today. You run the control plane yourself.
- Not a Firecracker fork. The hypervisor code is first-party and the
  snapshot format is its own.

## Further reading

- [`docs/architecture.md`](https://github.com/ip888/Rust-nano-vm/blob/main/docs/architecture.md)
- [`docs/kvm-host.md`](https://github.com/ip888/Rust-nano-vm/blob/main/docs/kvm-host.md)
- [`docs/restart-recovery.md`](https://github.com/ip888/Rust-nano-vm/blob/main/docs/restart-recovery.md)
- [`docs/rbac.md`](https://github.com/ip888/Rust-nano-vm/blob/main/docs/rbac.md)
