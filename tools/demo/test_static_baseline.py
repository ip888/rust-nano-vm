import json
import subprocess
import sys
import unittest
from unittest.mock import patch

from static_baseline import cleanup_container, session


class Cleanup(unittest.TestCase):
    def test_cli_exit_still_checks_container(self):
        with patch("static_baseline.cleanup_container") as cleanup, self.assertRaises((json.JSONDecodeError, BrokenPipeError)):
            session([sys.executable, "-c", "raise SystemExit(5)"], 1, "trial")
        cleanup.assert_called_once_with("trial")

    def test_cleanup_targets_exact_owned_id(self):
        def result(value):
            return subprocess.CompletedProcess([], 0, value)
        with patch("static_baseline.docker", side_effect=[
                result("abc\n"), result("abc"), result("")]) as invoke:
            cleanup_container("trial")
        query = invoke.call_args_list[0].args
        self.assertIn("label=nanovm.trial=trial", query)
        self.assertIn("name=^/trial$", query)
        self.assertEqual(invoke.call_args_list[1].args, ("rm", "-f", "abc"))
