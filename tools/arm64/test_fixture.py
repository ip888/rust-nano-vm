import hashlib
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

from check_tree import validate
from fixture import HERE, newc, pinned


class Contract(unittest.TestCase):
    def test_tampered_input(self):
        with self.assertRaises(ValueError):
            pinned(HERE / "init", "0" * 64)
        self.assertEqual(pinned(HERE / "init", hashlib.sha256((HERE / "init").read_bytes()).hexdigest()),
                         (HERE / "init").read_bytes())

    def test_reject_links_and_oversize(self):
        with tempfile.TemporaryDirectory() as tmp:
            link = Path(tmp) / "input"
            link.symlink_to(HERE / "init")
            with self.assertRaises(OSError):
                pinned(link, "0" * 64)
            link.unlink()
            with link.open("wb") as out:
                out.truncate((32 << 20) + 1)
            with self.assertRaisesRegex(ValueError, "size"):
                pinned(link, "0" * 64)

    def test_newc(self):
        image = newc([("init", 0o100755, b"test", 0, 0), ("TRAILER!!!", 0, b"", 0, 0)])
        self.assertEqual(len(image) % 512, 0)
        self.assertEqual(image[:6], b"070701")
        self.assertEqual(image[110:120], b"init\0\0test")

    def test_compiled_properties(self):
        source = HERE.parents[1] / "crates/vm-kvm/src/arm64.dts.in"
        dts = source.read_text().replace("INITRD_START", "0x4c000000").replace("INITRD_END", "0x4c001000")
        with tempfile.TemporaryDirectory() as tmp:
            original = Path(tmp) / "original.dtb"
            subprocess.run(["dtc", "-I", "dts", "-O", "dtb", "-o", str(original)],
                           input=dts, text=True, check=True)
            validate(original, 4096)
            with self.assertRaises(ValueError):
                validate(original, 4097)
            for node, key, value in [
                ("/interrupt-controller@8000000", "reg", "0 8000000 0 10000 0 8000000 0 20000"),
                ("/interrupt-controller@8000000", "phandle", "0"),
                ("/interrupt-controller@8000000", "phandle", "ffffffff"),
                ("/interrupt-controller@8000000", "phandle", "1 2"),
                ("/interrupt-controller@8000000", "status", "disabled"),
                ("/timer", "status", "disabled"), ("/psci", "status", "disabled"),
                ("/timer", "status", "okay "),
                ("/timer", "interrupt-parent", "abcd"), ("/timer", "always-on", "1"),
                ("/timer", "interrupts-extended", "1 1 d 4"),
                ("/psci", "method", "smc"), ("/timer", "interrupts", "1 d 4"),
                ("/virtio_mmio@a000000", "interrupts", "0 1 4"),
                ("/memory@40000000", "reg", "0 40000000 0 1000"),
            ]:
                with self.subTest(node=node):
                    bad = Path(tmp) / "bad.dtb"
                    shutil.copyfile(original, bad)
                    fmt = "s" if key in ("method", "status") else "x"
                    subprocess.run(["fdtput", "-t", fmt, str(bad), node, key, *([value] if fmt == "s" else value.split())], check=True)
                    with self.assertRaises(ValueError):
                        validate(bad, 4096)

            subprocess.run(["fdtput", "-d", str(original), "/timer", "always-on"], check=True)
            with self.assertRaisesRegex(ValueError, "always-on"):
                validate(original, 4096)
