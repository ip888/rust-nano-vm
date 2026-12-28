from pathlib import Path
import select
import subprocess
import sys
import tempfile
import unittest

from junit import CLASS, check_report, wait_for_group


class ReportTests(unittest.TestCase):
    def test_no_false_pass_for_stale_empty_skipped_or_failed_results(self):
        with tempfile.TemporaryDirectory() as scratch:
            report = Path(scratch) / "report.txt"
            good = (f"Test set: {CLASS}\n"
                    f"Tests run: 1, Failures: 0, Errors: 0, Skipped: 0, Time elapsed: 1 s -- in {CLASS}")
            report.write_text(good)
            check_report(report, None)
            with self.assertRaisesRegex(RuntimeError, "stale"):
                check_report(report, report.stat().st_mtime_ns)
            for field in ("Tests run", "Errors", "Failures", "Skipped"):
                old = int(field == "Tests run")
                report.write_text(good.replace(f"{field}: {old}", f"{field}: {1-old}"))
                with self.subTest(field=field), self.assertRaises(RuntimeError):
                    check_report(report, None)
            for invalid in (good + "\n" + good, "x" * 65537, good.replace(CLASS, "OtherTest")):
                report.write_text(invalid)
                with self.assertRaises(RuntimeError):
                    check_report(report, None)

class ProcessTests(unittest.TestCase):
    def test_exited_leader_cannot_leave_a_test_process_behind(self):
        # A live child keeps stdout open even after the leader exits.
        code = ("import subprocess, sys; "
                "subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(8)']); "
                "sys.exit(7)")
        with subprocess.Popen([sys.executable, "-c", code], start_new_session=True,
                              stdout=subprocess.PIPE) as proc:
            self.assertEqual(wait_for_group(proc, timeout=4), 7)
            self.assertTrue(select.select([proc.stdout], [], [], 2)[0])
            self.assertEqual(proc.stdout.read(1), b"")

    def test_timeout_reaps_leader(self):
        with subprocess.Popen([sys.executable, "-c", "import time; time.sleep(8)"],
                              start_new_session=True) as proc:
            with self.assertRaises(subprocess.TimeoutExpired):
                wait_for_group(proc, timeout=0.1)
            self.assertIsNotNone(proc.returncode)
