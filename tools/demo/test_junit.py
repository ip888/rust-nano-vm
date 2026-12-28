from pathlib import Path
import tempfile
import unittest

from junit import CLASS, check_report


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
