import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from capture_profile import sample


@unittest.skipUnless(sys.platform == "linux", "Linux procfs only")
class Capture(unittest.TestCase):
    def test_reaped_child_io_counted_once(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "bytes"
            before = sample()
            code = """import pathlib,sys
pathlib.Path(sys.argv[1]).write_bytes(b'x' * 1048576)
print('written', flush=True)
input()
"""
            with subprocess.Popen([sys.executable, "-IB", "-c", code, path], text=True,
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
                self.assertEqual(proc.stdout.readline(), "written\n")
                live = sample()
                proc.communicate("\n", timeout=5)
                self.assertEqual(proc.returncode, 0)
            after = sample()
            for row in (live, after):
                self.assertGreaterEqual(row["wchar"] - before["wchar"], 1048576)
                self.assertLess(row["wchar"] - before["wchar"], 2 * 1048576)
