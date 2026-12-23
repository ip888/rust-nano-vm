# KVM host setup

The real (non-mock) backend requires a Linux host with `/dev/kvm`
accessible. This page summarises the host requirements; the
authoritative checklist lives in
[`docs/kvm-host.md`](https://github.com/ip888/Rust-nano-vm/blob/main/docs/kvm-host.md).

## Quick check

```sh
ls -la /dev/kvm                 # mode 0660, owned root:kvm
grep -E 'vmx|svm' /proc/cpuinfo # at least one flag must appear
```

If `/dev/kvm` is missing but the CPU flags are present, your BIOS is
disabling virtualisation — enable **Intel VT-x** or **AMD-V** in
firmware. On Ubuntu, `kvm-ok` exits 0 if the host is usable.

## Supported hosts

- **Linux x86_64** with `CONFIG_KVM` and a CPU that supports VT-x or
  AMD-V.
- The current KVM backend is **x86-specific**. ARM64 (aarch64) is a
  v2 goal — it needs virtio-mmio quirks, bootstrap differences,
  serial driver selection and a parallel kernel fragment.

## Not supported

- macOS and Windows hosts. Use the mock backend for development on
  those machines, then run the KVM backend on a Linux dev box, a
  Hetzner / AWS / GCP bare-metal instance, or a nested-virt VM that
  surfaces `/dev/kvm` to the guest.
- Container runtimes without `/dev/kvm` passthrough. Docker Desktop
  and GitHub-hosted Actions runners do not expose it. The workspace
  test suite is designed to be green without `/dev/kvm`; integration
  tests that need KVM skip cleanly when the device is missing.

## Running without `/dev/kvm`

Most development can proceed on the mock backend:

- Every control-plane HTTP route (`/v1/*`) works unchanged.
- The CLI, Java SDK and Testcontainers driver all exercise the same
  routes against the mock backend.
- Unit tests and workspace-wide `cargo test --workspace` stay green
  without `/dev/kvm`.

See the [Quickstart](quickstart.md) for the mock-backend walk-through.
