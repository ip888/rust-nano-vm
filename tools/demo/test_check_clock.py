from unittest import TestCase
from unittest.mock import Mock, patch

from check_clock import exercise, sample


class ClockTest(TestCase):
    def test_rejects_stale_future_and_failed_samples(self):
        with patch("check_clock.time.time", return_value=100):
            for status, epoch in [(0, 97), (0, 103), (1, 100)]:
                api = Mock(return_value={"exit_code": status, "stdout": str(epoch)})
                with self.assertRaises(RuntimeError):
                    sample(api, 3)
                # A retry or a client-side date setter could mask stale time.
                api.assert_called_once_with("/vms/3/exec", "POST", {
                    "program": "/nanovm/busybox", "args": ["date", "+%s"], "timeout_ms": 3000,
                })

    def test_age_precedes_restore_and_failure_stops_before_http(self):
        calls = []

        def api(path, method):
            calls.append(path)
            if path.endswith("/snapshot"):
                return {"id": 9}
            if path.endswith("/fork"):
                return {"vm": {"id": 2}}

        with patch("check_clock.launch", return_value=(1, {"requests_served": 1})), \
                patch("check_clock.sample", side_effect=[100, 100]), \
                patch("check_clock.time.sleep", side_effect=calls.append), \
                patch("check_clock.probe") as probe:
            with self.assertRaisesRegex(RuntimeError, "did not advance"):
                exercise(api, "python", 384)
            probe.assert_not_called()
        self.assertEqual(calls, ["/vms/1/snapshot", "/vms/1", 6, "/snapshots/9/fork"])
