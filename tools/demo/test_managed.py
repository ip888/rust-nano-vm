"""Local session metadata and ownership tests without starting guests."""
import stat
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

if sys.platform == "linux":
    import managed


@unittest.skipUnless(sys.platform == "linux", "Linux package")
class Ownership(unittest.TestCase):
    def setUp(self):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        self.root = Path(d.name)

    def test_marker_binds_directory(self):
        a, b = self.root/"a"/"sample", self.root/"b"/"sample"
        for name in (a, b):
            name.mkdir(parents=True)
        self.assertNotEqual(managed.marker(a, "sid"), managed.marker(b, "sid"))

    def test_lock_and_state(self):
        app = self.root/"sample"
        managed.directory(app)
        with managed.lock(app) as owner, managed.lock(app) as other:
            self.assertIsNotNone(owner)
            self.assertIsNone(other)
            managed.save(app, dict(reserved=256))
            self.assertEqual(managed.record(app), dict(reserved=256))
        with managed.lock(app) as fresh:
            self.assertIsNotNone(fresh)

    def test_peers_cannot_inflate_available_memory(self):
        app = self.root/"sample"
        managed.directory(app)
        with patch("managed.STATE", self.root):
            for cost in (-1, 0.5, 65537, False, None):
                managed.save(app, dict(reserved=cost))
                with self.assertRaisesRegex(RuntimeError, "reservation"):
                    managed.peers(None)
            managed.save(app, dict(reserved=256))
            self.assertEqual(managed.peers(None), 256)
            self.assertEqual(managed.peers(app), 0)

    def test_symlink_and_unsafe_mode_rejected(self):
        alias = self.root/"alias"
        alias.symlink_to(self.root)
        with self.assertRaises(RuntimeError):
            managed.directory(alias)
        other = self.root/"open"
        other.mkdir()
        # Simulate group traversal without granting it on the test host.
        info = other.lstat()
        with patch.object(Path, "lstat") as metadata:
            metadata.return_value.st_uid = info.st_uid
            metadata.return_value.st_mode = stat.S_IFDIR | 0o710
            with self.assertRaises(RuntimeError):
                managed.directory(other)
