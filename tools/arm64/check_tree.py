"""Check the compiled board contract using libfdt, independent of the DTS emitter."""
from pathlib import Path
import subprocess
import sys


def validate(tree, initrd_size):
    def get(node, key, kind="x"):
        return subprocess.check_output(["fdtget", "-t", kind, str(tree), node, key], text=True).removesuffix("\n")

    def cells(node, key):
        return tuple(int(n, 16) for n in get(node, key).split())

    def expect(node, key, value):
        found = get(node, key, "s") if isinstance(value, str) else cells(node, key)
        if found != value:
            raise ValueError(f"{node} {key} expected {value!r}, found {found!r}")

    gic = "/interrupt-controller@8000000"
    expect("/", "compatible", "nanovm,arm64-v1")
    expect("/", "#address-cells", (2,))
    expect("/", "#size-cells", (2,))
    def properties(node):
        return set(subprocess.check_output(["fdtget", "-p", str(tree), node], text=True).splitlines())

    parent = cells(gic, "phandle")
    if len(parent) != 1 or parent[0] in (0, 0xffffffff):
        raise ValueError("GIC requires one valid phandle")
    expect("/", "interrupt-parent", parent)
    for node in (gic, "/timer", "/psci", "/cpus/cpu@0", "/pl011@9000000", "/virtio_mmio@a000000"):
        keys = properties(node)
        if "status" in keys and get(node, "status", "s") not in ("ok", "okay"):
            raise ValueError(f"{node} disabled")
        if "interrupt-parent" in keys:
            expect(node, "interrupt-parent", parent)
        if "interrupts-extended" in keys:
            raise ValueError(f"{node} overrides the board interrupt routing")
    if "always-on" not in properties("/timer"):
        raise ValueError("timer must be always-on")
    expect("/timer", "always-on", ())
    expect("/memory@40000000", "reg", (0, 0x40000000, 0, 256 << 20))
    expect("/cpus/cpu@0", "reg", (0,))
    expect("/cpus/cpu@0", "enable-method", "psci")
    expect("/psci", "compatible", "arm,psci-0.2")
    expect("/psci", "method", "hvc")
    expect(gic, "compatible", "arm,gic-v3")
    expect(gic, "#interrupt-cells", (3,))
    expect(gic, "interrupt-controller", ())
    expect(gic, "reg", (0, 0x8000000, 0, 65536, 0, 0x80a0000, 0, 131072))
    expect(gic, "interrupts", (1, 9, 4))
    expect("/timer", "compatible", "arm,armv8-timer")
    expect("/timer", "interrupts", (1, 13, 4, 1, 14, 4, 1, 11, 4, 1, 10, 4))
    expect("/pl011@9000000", "reg", (0, 0x9000000, 0, 4096))
    expect("/pl011@9000000", "interrupts", (0, 1, 4))
    expect("/virtio_mmio@a000000", "compatible", "virtio,mmio")
    expect("/virtio_mmio@a000000", "reg", (0, 0xa000000, 0, 4096))
    expect("/virtio_mmio@a000000", "interrupts", (0, 16, 1))
    expect("/chosen", "stdout-path", "/pl011@9000000")
    expect("/chosen", "bootargs", "console=ttyAMA0,115200 earlycon=pl011,0x09000000 "
           "panic=-1 rdinit=/init NANOVM_AGENT_VSOCK=1024")
    if not 0 < initrd_size <= 62 << 20:
        raise ValueError("initramfs outside reservation")
    expect("/chosen", "linux,initrd-start", (0, 0x4c000000))
    expect("/chosen", "linux,initrd-end", (0, 0x4c000000 + initrd_size))


if __name__ == "__main__":
    folder = Path(sys.argv[1])
    validate(folder / "board.dtb", (folder / "initramfs.cpio").stat().st_size)
    print("PASS single-vCPU ARM64 board properties. No guest execution.")
