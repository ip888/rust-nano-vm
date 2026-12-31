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
