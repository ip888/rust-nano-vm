# ARM64 KVM feasibility probe

This developer experiment checks whether Linux can initialize one temporary
ARM64 vCPU. It does not boot Linux, run a workload or restore a snapshot.
The published [real guest Quick Start](../README.md#quick-start-from-the-linux-download)
still requires Linux x86-64. To practice the lifecycle on ARM64, use the
[offline simulation](portable.md).

## Host check

On an authorized native Linux ARM64 machine with the repository toolchain
and existing read/write access to KVM, use a regular account. Do not change
permissions, enable nesting or use sudo for this test.

```sh
uname -sm
cargo run --locked -p vm-kvm --features arm64-probe --example arm64_probe -- --probe
```

Expect Linux aarch64. Build with only the probe feature. The full KVM feature
selects the existing x86 boot and machine-state code. The probe uses the same
Rust KVM bindings. It checks API 12, single-register access and PSCI 0.2,
creates a VM, queries its preferred target and initializes vCPU 0. All handles
are scoped to the probe. It registers no guest RAM and never calls KVM_RUN.

An exit code of 0 from `--probe` means initialization succeeded. Record the
target, host CPU, kernel and commit. Exit 1 identifies a host or KVM failure.
Exit 2 indicates incorrect arguments. Run `--help` to see usage without
accessing the device. A compiler error is a failed build, independent of
the probe result. CI checks native builds and refusal paths only.

## Backend boundaries and acceptance

Keep the existing Hypervisor contract. Separate machine boot and state
capture from guest memory, lifecycle and virtio queue logic. Before exposing
an ARM engine, require the following on real hardware.

1. **Boot a single CPU.** Use a pinned uncompressed AArch64 Linux Image,
   a matching initramfs, native agent and static fixture. Validate header,
   placement, memory ranges and a device tree describing RAM, PSCI, timer,
   GICv3, serial console and virtio MMIO. Pass the tree address in x0 and
   clear x1 through x3. Require a guest boot identifier and agent handshake.
2. **Define a new restore format.** Require explicit architecture, format
   version, memory page size, CPU feature set, device layout and guest
   digests before mapping memory. Reject legacy x86 state, unknown features
   and mismatched targets. Quiesce device queues and vCPUs. Capture ARM
   registers, timers, interrupt controller and pending device state. Rebuild
   vCPU and redistributor topology in the original order before restoring
   state. No cross-architecture translation.
3. **Prove reuse and isolation.** Restore three workers from one snapshot.
   Check distinct identities and private writes, clock progress, entropy
   renewal, readiness and a trusted request. Exercise incompatible manifests,
   interrupted startup and teardown. Require zero residual processes, handles
   and guest directories. Repeat the existing Intel acceptance separately.

See the kernel's [KVM API](https://docs.kernel.org/virt/kvm/api.html),
[ARM64 boot protocol](https://docs.kernel.org/arch/arm64/booting.html)
and [GICv3 state ordering](https://docs.kernel.org/virt/kvm/devices/arm-vgic-v3.html).

## Reproducible qualification record

First run the [device-free fixture checks](../tools/arm64/README.md).
For A1 use a clean checkout on an authorized Linux ARM64 KVM host.
Record whether the machine is bare metal or a VM with nested virtualization
from independent host inventory. The script records your declaration.
Use `bash tools/arm64/qualify.sh native` for bare metal or replace
`native` with `nested` for a VM. Capture stdout, stderr and the exit code.
This adds `--gicv3` to the probe to require a real, disposable VGICv3
device after vCPU initialization. It leaves guest memory unmapped.
Check CPU, kernel, page size, commit, binary digest and cleanup in the
record. A zero exit qualifies initialization only. GIC programming, interrupt
delivery, timer behavior and native guest execution need separate tests.

For A2 require serial output and a boot ID from the pinned Image, agent
protocol v1 ping on vsock 1024, then `/bin/busybox cat /sample` with exit 0
and the exact line `NanoVM ARM64 fixture v1`. Record monotonic offsets for
VM start, agent readiness and first result. Stop on a timeout or mismatch.
For A3 also time snapshot creation, first restore and each subsequent
restore separately. Complete the isolation checks above before A4. Report
trial counts, failures, peak memory and cleanup time alongside percentiles.
Repeat on a native host before publishing any performance or support claim.
