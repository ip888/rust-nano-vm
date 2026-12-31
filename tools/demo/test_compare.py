import unittest
from unittest.mock import Mock, patch

from compare import batch


class CompareTests(unittest.TestCase):
    def test_charges_every_phase_once(self):
        api = Mock(side_effect=[{"id": 10}, None, {"vm": {"id": 2}},
                                {"content": [65]}, None, None, {"snapshots": []}, {"vms": []}])
        with patch("compare.micros", side_effect=[0, 100, 115, 119]), \
                patch("compare.launch", return_value=(1, {"requests_served": 1})), \
                patch("compare.sync_clock"), patch("compare.probe", side_effect=[
                    {"requests_served": 2, "token": "a"},
                    {"requests_served": 3, "token": "b"}]):
            result = batch(api, "python", 384, 1, True)
        self.assertEqual(result, {"setup_us": 100, "cases_us": [15], "cleanup_us": 4})
        self.assertEqual(api.call_count, 8)

    def test_fails_closed_on_dirty_state_or_leaks(self):
        with patch("compare.launch", return_value=(1, {"requests_served": 1})):
            with patch("compare.probe", return_value={"requests_served": 3}), \
                    self.assertRaisesRegex(RuntimeError, "state"):
                batch(Mock(), "python", 384, 1, False)
            with patch("compare.probe", side_effect=[
                    {"requests_served": 2, "token": "a"},
                    {"requests_served": 3, "token": "b"}]), \
                    self.assertRaisesRegex(RuntimeError, "cleanup"):
                batch(Mock(side_effect=[None, {"snapshots": [1]}]), "python", 384, 1, False)
