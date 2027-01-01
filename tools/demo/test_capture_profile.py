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

    def test_residency_cpu_includes_waited_child(self):
        from resident import cpu_us
        before = cpu_us()
        subprocess.run([sys.executable, "-IB", "-c",
                        "import time; start=time.process_time()\nwhile time.process_time()-start < 0.03: pass"],
                       check=True, timeout=10)
        after = cpu_us()
        self.assertGreaterEqual(sum(after.values()) - sum(before.values()), 25000)

    def test_pressure_refusal_keeps_controller_identity(self):
        from types import SimpleNamespace
        from unittest.mock import patch
        import resident
        args = SimpleNamespace(app="go", workers=2, budget_mib=512, runtime=Path("/runtime"),
                               output=Path("/out"), archive=Path("/input/image"), sha256="image")
        report = {}
        host = resident.Host(4096, 8192, 4096, 2, 0)
        with (patch("resident.oom_count", return_value=0),
              patch("resident.verify_runtime"), patch("resident.headroom"),
              patch("resident.digest", side_effect=lambda path: path.name),
              patch("resident.Host.read", return_value=host),
              patch("resident.subprocess.run"), patch("resident.run_private") as start,
              self.assertRaises(resident.Busy) as error):
            resident.profile(args, None, report)
        self.assertEqual(error.exception.status["reason"], "pressure")
        self.assertEqual(report["controller"], "nanovm-control-plane")
        self.assertEqual(report["engine"], "nanovm-vmm-child")
        self.assertEqual(report["jailer"], "nanovm-jailer")
        self.assertEqual(report["forks"], [])
        start.assert_not_called()
