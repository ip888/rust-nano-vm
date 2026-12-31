import hashlib
from pathlib import Path
import struct
import tempfile
import unittest
from unittest.mock import patch

from dynamic_elf import LOADER, PINS, dependencies, resolve
from static_image import static_elf


def example(kind=3, name=b"libc.so.6", tag=0, address=400):
    data = bytearray(512)
    struct.pack_into("<16sHHIQQQIHHHHHH", data, 0, b"\x7fELF\2\1\1", kind, 62, 1,
                     250, 64, 0, 0, 64, 56, 3, 0, 0, 0)
    interp = b"/lib64/ld-linux-x86-64.so.2\0"
    data[260:260+len(interp)] = interp
    for i, (section, start, size) in enumerate(((1, 0, 512), (3, 260, len(interp)), (2, 304, 80))):
        struct.pack_into("<IIQQQQQQ", data, 64 + 56*i, section, 5, start, start, 0, size, size, 1)
    struct.pack_into("<10Q", data, 304, 1, 0, 5, address, 10, len(name)+1, tag, 0, 0, 0)
    data[400:400+len(name)] = name
    return bytes(data)


class DynamicElf(unittest.TestCase):
    def test_requires_explicit_profile(self):
        for kind in (2, 3):
            self.assertEqual(dependencies(example(kind)), {LOADER, "libc.so.6"})
            with self.assertRaises(ValueError):
                static_elf(example(kind))

    def test_forbidden_metadata(self):
        for tag in (15, 29, 0x6ffffefb, 0x6ffffefc, 0x7ffffffd, 0x7fffffff, 1, 5, 10):
            with self.subTest(tag=tag), self.assertRaises(ValueError):
                dependencies(example(tag=tag))

    def test_bad_elf(self):
        for data in (example(1), example()[:-1], example(name=b"../libc.so.6"),
                     example(name=b"libother.so"), example(address=510),
                     example().replace(b"/lib64", b"/other"),
                     example().replace(b"\x3e\0", b"\xb7\0", 1)):
            with self.assertRaises(ValueError):
                dependencies(data)

    def test_runtime_pins_and_minimal_closure(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            pins = {name: hashlib.sha256(name.encode()).hexdigest() for name in PINS}
            for name in pins:
                (root / name).write_bytes(name.encode())
            with self.assertRaisesRegex(ValueError, "digest"):
                resolve(example(), root)
            with patch.dict(PINS, pins):
                self.assertEqual(set(resolve(example(), root)), {
                    "lib64/" + LOADER, "lib/x86_64-linux-gnu/libc.so.6"})
                (root / LOADER).unlink()
                (root / LOADER).symlink_to(root / "libc.so.6")
                with self.assertRaises(OSError):
                    resolve(example(), root)
