import gzip
import hashlib
import json
import os
import shlex
import stat
import struct
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import static_image as image
from binary import check_row, wait


def elf(kind=2, machine=62, tag=1, entry=0x400078):
    header = struct.pack("<16sHHIQQQIHHHHHH", b"\x7fELF\x02\x01\x01", kind, machine,
                         1, entry, 64, 0, 0, 64, 56, 1, 0, 0, 0)
    return header + struct.pack("<IIQQQQQQ", tag, 5, 0, 0x400000, 0, 121, 121, 4096) + b"X"


def unpack(path):
    raw = gzip.decompress(path.read_bytes())
    entries = {}
    while raw:
        assert raw.startswith(b"070701")
        fields = [int(raw[i:i+8], 16) for i in range(6, 110, 8)]
        _, mode, uid, gid, _, mtime, size, *_, length, _check = fields
        assert uid == gid == mtime == 0
        name = raw[110:109+length].decode()
        assert name not in entries
        raw = raw[(110 + length + 3) & ~3:]
        if name == "TRAILER!!!":
            assert not raw
            return entries
        assert stat.S_ISDIR(mode) or stat.S_ISREG(mode)
        entries[name] = (mode, raw[:size])
        raw = raw[(size + 3) & ~3:]
    raise AssertionError("missing trailer")


class StaticImage(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.manifest = self.root / "demo.json"
        self.app = self.root / "app"
        self.app.write_bytes(elf())
        self.fixture = self.root / "one"
        self.fixture.write_bytes(b"fixture")
        self.cfg = {"binary": "app", "args": ["a; echo $HOME", "'\" ", ""],
                        "fixtures": ["one"], "ready_file": "ready", "fork_ack": True}
        self.manifest.write_text(json.dumps(self.cfg))
        self.output = self.root / "out"
        self.bb = self.root / "busybox"
        self.bb.write_bytes(b"test-only")

    def pack(self):
        with patch.object(image, "BUSYBOX", hashlib.sha256(b"test-only").hexdigest()):
            image.pack(self.manifest, self.app, self.bb, self.output)

    def test_digest_binds_packed_app(self):
        with patch.object(image, "BUSYBOX", hashlib.sha256(b"test-only").hexdigest()):
            with self.assertRaisesRegex(ValueError, "SHA-256"):
                image.pack(self.manifest, self.app, self.bb, self.output, sha256="0"*64)
            self.assertFalse(self.output.exists())
            image.pack(self.manifest, self.app, self.bb, self.output,
                       sha256=hashlib.sha256(elf()).hexdigest())

    def test_direct_binary_matches_manifest_and_reads_app_once(self):
        self.manifest.write_text(json.dumps({"binary": "app", "guest_port": 8080}))
        self.pack()
        other = self.root / "direct"
        agent = self.root / "agent"
        agent.write_bytes(elf())
        with patch.object(image, "BUSYBOX", hashlib.sha256(b"test-only").hexdigest()), \
                patch.object(image, "file_bytes", wraps=image.file_bytes) as reads:
            image.pack_binary(self.app, 8080, agent, self.bb, other,
                              sha256=hashlib.sha256(elf()).hexdigest())
            self.assertEqual([c.args[0] for c in reads.call_args_list], [self.app, agent, self.bb])
        self.assertEqual((other / "guest.cpio.gz").read_bytes(),
                         (self.output / "guest.cpio.gz").read_bytes())

    def test_direct_binary_checks_before_output(self):
        def pack():
            image.pack_binary(self.app, 8080, self.app, self.bb, self.output, sha256="0"*64)
        with patch.object(image, "BUSYBOX", hashlib.sha256(b"test-only").hexdigest()):
            with self.assertRaisesRegex(ValueError, "SHA-256"):
                pack()
            self.app.chmod(stat.S_ISUID | 0o700)
            with self.assertRaisesRegex(ValueError, "world-writable"):
                pack()
            self.app.unlink()
            self.app.symlink_to(self.fixture)
            with self.assertRaisesRegex(OSError, "symlink"):
                pack()
        self.assertFalse(self.output.exists())

    def test_binary_permissions(self):
        for mode in (0o4755, 0o2755, 0o777):
            self.app.chmod(mode)
            with self.assertRaisesRegex(ValueError, "world-writable"):
                self.pack()

    def test_formats(self):
        image.static_elf(elf())
        for bad, hint in [(b"MZ", "Windows"), (b"\xcf\xfa\xed\xfe", "Mach-O"),
                          (elf(machine=183), "ARM"), (elf(tag=3), "interpreter"),
                          (elf(tag=2), "dynamic"), (elf(kind=3), "ET_EXEC"),
                          (elf(entry=0), "entry point"), (elf()[:-1], "truncated"),
                          (elf()[:70], "program headers"), (b"#!/bin/sh", "Script.*ELF"),
                          (b"#!/usr/bin/env python3", "app run sample"),
                          (b"#!/usr/bin/env node", "static server"),
                          (b"PK\x03\x04", "JAR.*source Quickstart"),
                          (b"PK\x05\x06", "ZIP.*ELF")]:
            with self.subTest(hint=hint), self.assertRaisesRegex(ValueError, hint):
                image.static_elf(bad)

    def test_manifest_restrictions(self):
        for change in ({"binary": "/bin/sh"}, {"fixtures": [".env"]}, {"fixtures": [".."]},
                       {"fixtures": ["x/y"]}, {"fixtures": ["app"]}, {"fixtures": ["one"]*2},
                       {"ready_file": "a?b"}, {"guest_port": 8888}, {"fork_ack": 1},
                       {"network": True}, {"memory_mib": 513}, {"memory_mib": 0},
                       {"args": ["x\0"]}, {"args": ["a"]*33}, {"args": "cmd"}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                image.parse(json.dumps(dict(self.cfg, **change)))
        with self.assertRaisesRegex(ValueError, "duplicate"):
            image.parse('{"binary":"a","binary":"b","guest_port":8080}')
        for user_port in (22, True, 65536):
            with self.assertRaises(ValueError):
                image.parse(json.dumps({"binary": "test", "guest_port": user_port}))

    def test_file_requires_separate_ack(self):
        for value in [False, None]:
            with self.assertRaisesRegex(ValueError, "fork_ack"):
                image.parse(json.dumps(dict(self.cfg, fork_ack=value)))
        with self.assertRaisesRegex(ValueError, "separate"):
            image.parse(json.dumps(dict(self.cfg, ready_file="fork-ack")))

    def test_links_and_non_regular_inputs(self):
        self.fixture.unlink()
        self.fixture.symlink_to(self.app)
        with self.assertRaises(OSError):
            self.pack()
        self.fixture.unlink()
        os.link(self.app, self.fixture)
        with self.assertRaises(ValueError):
            self.pack()
        self.fixture.unlink()
        os.mkfifo(self.fixture)
        with self.assertRaises(ValueError):
            self.pack()
        self.assertFalse(self.output.exists())

    def test_ancestor_symlink_and_output_collision(self):
        link = self.root / "link"
        link.symlink_to(self.root, target_is_directory=True)
        with self.assertRaises(OSError):
            image.file_bytes(link / "app", 1024)
        self.output.symlink_to(link)
        with self.assertRaises(FileExistsError):
            self.pack()
        self.assertFalse((self.root / "guest.cpio.gz").exists())

    def test_size_pin_and_invalid_agent(self):
        with self.assertRaisesRegex(ValueError, "BusyBox"):
            image.pack(self.manifest, self.app, self.bb, self.output)
        with self.assertRaisesRegex(ValueError, "ELF"):
            image.pack(self.manifest, self.fixture, self.bb, self.output)
        with self.fixture.open("wb") as f:
            f.truncate(image.MIB + 1)
        with self.assertRaises(ValueError):
            self.pack()
        self.assertFalse(self.output.exists())

    def test_reproducible_minimal_archive_and_literal_args(self):
        (self.root / "secret").write_text("HIDDEN")
        self.pack()
        first = self.output / "guest.cpio.gz"
        self.output = self.root / "second"
        self.pack()
        self.assertEqual(first.read_bytes(), (self.output / first.name).read_bytes())
        entries = unpack(first)
        self.assertEqual(first.stat().st_mode & 0o777, 0o600)
        self.assertEqual(entries["data/one"], (0o100444, b"fixture"))
        self.assertEqual(entries["app"], (0o100555, elf()))
        self.assertNotIn(b"HIDDEN", gzip.decompress(first.read_bytes()))
        self.assertIn("nanovm/offline", entries)
        line = entries["nanovm/start"][1].decode().splitlines()[-1]
        self.assertEqual(shlex.split(line)[4:], ["/app", *self.cfg["args"]])

    def test_replay_and_counter_fail_closed(self):
        row = {"seed": "a"*32, "fixture": "WarmSeed", "count": 1, "nonce": "b"*32}
        seen = set()
        check_row(row, 1, row["seed"], seen)
        for key, value in (("count", 2), ("seed", "c"*32), ("nonce", "b"*32)):
            with self.assertRaises(RuntimeError):
                check_row(dict(row, **{key: value}), 1, row["seed"], seen)

    def test_deadline(self):
        with self.assertRaisesRegex(RuntimeError, "deadline"):
            wait(lambda: (_ for _ in ()).throw(TimeoutError()), 0)
