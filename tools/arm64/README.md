# Reproduce the Linux ARM64 boot fixture

For developers testing the [ARM64 contract](../../docs/arm64-kvm.md).
This builds guest files and checks their layout without opening KVM.
The released engine still requires Linux x86-64.

Use a clean Linux x86-64 checkout with Rust 1.100.1, its
`aarch64-unknown-linux-musl` standard library, Python 3.11+, curl,
GNU coreutils and device-tree-compiler (dtc, fdtget and fdtput).
Use a private build directory without spaces. From the repository root run

```sh
bash tools/arm64/verify.sh
```

The offline stage reads back the kernel, initramfs and device tree from
a fresh RAM mapping. It checks each file against an independent mutation
and rejects conflicting modes before any hardware initialization.

The script prints a new private workspace. Retain its board directory for
comparison and remove your workspace when done. To reuse local packages
pass a directory containing linux.deb and busybox.deb as the sole argument.
For a fully cached Cargo checkout set CARGO_NET_OFFLINE=true.
The kernel is Debian trixie linux-image-6.12.117+deb13-cloud-arm64
6.12.117-1. BusyBox is busybox-static 1.37.0-6+b9 for arm64. The script
pins exact HTTPS paths. Package hashes came from the ARM64 Packages.xz
index checked against InRelease using [Debian archive keys](https://ftp-master.debian.org/keys.html).
If a mirror rotates, use a verified cache or the same package from Debian
Snapshot. Never substitute a newer build under the old digest.

SHA256SUMS binds both inputs, the static guest-agent release ELF produced
by build-agent.sh, the uncompressed Image, deterministic newc archive and
compiled v17 DTB. Any change requires reviewing source and package provenance
and reproducing all outputs twice before updating the pins. Do not commit
generated artifacts. Other builders can run the Rust tests separately.

The one-CPU board reserves 256 MiB starting at 0x40000000, initramfs at
0x4c000000 and the last 2 MiB for the DTB. The example checks the Image
header, computes PC, sets x0 to the DTB address and x1 through x3 to zero
in the plan. check_tree.py compares the compiled properties with the board
contract, including GICv3, PSCI over HVC, timer interrupts, PL011 and virtio
MMIO. Guest init loads matching MMIO and vsock modules before starting the
agent on port 1024. It includes a trusted read-only /sample. Native tests
must still prove boot, agent connectivity and a useful guest result.

## Optional ARM64 userspace smoke test on Linux x86-64

Run unprivileged with bsdtar and qemu-aarch64-static available in /usr/bin
or /bin. Use the private workspace reported by verify.sh and the directory
containing its pinned linux.deb. For an uncached build both are in the
same workspace. No network, root access or host binfmt registration is
required for this step.

```bash
python3 -EsB tools/arm64/userspace.py "$workspace/board" "$cache"
```

The test rechecks the board and package digests, kernel config, BusyBox
applets, init syntax and sample bytes. It sends a ping to the packaged
ARM64 agent over standard input. All ARM64 programs run under QEMU user
emulation with the host kernel. Boot, module loading, vsock and hardware
virtualization still require independent guest tests.
