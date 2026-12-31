"""Exercise the pinned ARM64 initramfs with unprivileged QEMU user emulation."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

from fixture import HERE, members, pinned, require

CONFIG = "./boot/config-6.12.117+deb13-cloud-arm64"
BUILTIN = ("ARM_GIC_V3", "ARM_PSCI_FW", "ARM_ARCH_TIMER", "ARM64_4K_PAGES",
           "SERIAL_AMBA_PL011_CONSOLE", "DEVTMPFS", "BLK_DEV_INITRD",
           "BINFMT_SCRIPT", "BINFMT_ELF", "VIRTIO")
MODULAR = ("VIRTIO_MMIO", "VSOCKETS", "VIRTIO_VSOCKETS")
ENV = {"PATH": "/usr/bin:/bin", "LC_ALL": "C"}


def check_config(config):
    lines = set(config.splitlines())
    for names, value in ((BUILTIN, "y"), (MODULAR, "m")):
        for name in names:
            setting = f"CONFIG_{name}={value}"
            require(setting in lines, "missing " + setting)


def check_pong(data):
    row = json.loads(data)
    require(row == {"version": 1, "id": 7, "result": {"Ok": {"kind": "pong"}}}
            and type(row["id"]) is int and type(row["version"]) is int, "wrong agent reply")


def main(board, cache):
    require(os.geteuid() != 0, "use an unprivileged account")
    pins = {name: digest for digest, name in
            (line.split() for line in (HERE / "SHA256SUMS").read_text().splitlines())}
    for name in ("Image", "board.dtb"):
        pinned(board / name, pins[name])
    archive = pinned(board / "initramfs.cpio", pins["initramfs.cpio"])
    kernel = pinned(cache / "linux.deb", pins["linux.deb"])
    check_config(members(kernel, [CONFIG])[CONFIG].decode())
    with tempfile.TemporaryDirectory() as tmp:
        # Only copy selected bytes from the already verified in-memory archive.
        # Never unpack device nodes, mount filesystems or run init on the host.
        for member in ("bin/busybox", "bin/nanovm-agent", "init", "sample"):
            target = Path(tmp) / Path(member).name
            data = subprocess.run(["bsdtar", "-xOf", "-", member], input=archive,
                                  stdout=subprocess.PIPE, check=True, cwd=tmp,
                                  env=ENV, timeout=10).stdout
            if member == "bin/nanovm-agent":
                require(hashlib.sha256(data).hexdigest() == pins[target.name], "agent mismatch")
            if member == "init":
                require(data == (HERE / "init").read_bytes(), "init mismatch")
            target.write_bytes(data)
            target.chmod(0o500 if member.startswith("bin/") else 0o400)

        def run(binary, *args, stdin=b""):
            return subprocess.run(["qemu-aarch64-static", "./" + binary, *args],
                                  cwd=tmp, input=stdin, env=ENV, check=True,
                                  stdout=subprocess.PIPE, timeout=10).stdout

        run("busybox", "sh", "-n", "init")
        applets = set(run("busybox", "--list").splitlines())
        require({b"sh", b"insmod", b"mount", b"cat"} <= applets, "missing BusyBox applets")
        require(run("busybox", "cat", "sample") == b"NanoVM ARM64 fixture v1\n", "sample mismatch")
        check_pong(run("nanovm-agent", stdin=b'{"version":1,"id":7,"body":{"op":"ping"}}\n'))
    print("PASS ARM64 userspace emulation, sample and agent stdio pong. No guest boot or KVM.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("board", type=Path)
    parser.add_argument("cache", type=Path)
    args = parser.parse_args()
    main(args.board, args.cache)
