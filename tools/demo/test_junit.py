from pathlib import Path
import tempfile
import unittest

from junit import CLASS, check_report


class ReportTests(unittest.TestCase):
    def test_no_false_pass_for_stale_empty_skipped_or_failed_results(self):
        with tempfile.TemporaryDirectory() as scratch:
            report = Path(scratch) / "report.xml"
            good = f'<testsuite name="{CLASS}" tests="1" errors="0" failures="0" skipped="0" />'
            report.write_text(good)
            check_report(report, None)
            with self.assertRaisesRegex(RuntimeError, "stale"):
                check_report(report, report.stat().st_mtime_ns)
            for field in ("tests", "errors", "failures", "skipped"):
                old = int(field == "tests")
                report.write_text(good.replace(f'{field}="{old}"', f'{field}="{1-old}"'))
                with self.subTest(field=field), self.assertRaises(RuntimeError):
                    check_report(report, None)
