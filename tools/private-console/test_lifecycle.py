from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import Mock, patch

from console import Access, Local, exit_code
from preset import CapacityError, Trial, finish


def child(script):
    return subprocess.Popen([sys.executable, "-IBu", "-c", script], stdin=subprocess.PIPE,
                            stdout=subprocess.PIPE, bufsize=0)


class Lifecycle(unittest.TestCase):
    @patch("preset.stage")
    @patch("preset.capacity", side_effect=CapacityError)
    @patch("preset.launch")
    def test_pressure_denies_launch(self, launch, *_):
        trial = Trial(None)
        trial.run()
        self.assertEqual(trial.status()["phase"], "capacity")
        self.assertEqual(exit_code(trial.status()), 1)
        launch.assert_not_called()

    def test_watchdog_interrupts_stalled_http(self):
        trial = Trial(None)
        with Local(trial) as server, socket.create_connection(server.server_address) as conn:
            conn.sendall(b"POST /claim HTTP/1.1\r\nHost: ")
            server.access.deadline = time.monotonic() + 0.25
            thread = threading.Thread(target=server.serve_trial)
            thread.start()
            thread.join(1.5)
            self.assertFalse(thread.is_alive())
            self.assertTrue(trial.cancel.is_set())

    def test_one_per_key_and_three_per_session(self):
        trial = Mock()
        access = Access(trial)
        _, auth = access.post("/claim", access.code, "", "")

        def request(suffix, key):
            return access.post("/run/rust" + suffix, auth["session"], auth["csrf"], key * 32)[0]

        trial.status.return_value = {"phase": "idle", "workers": []}
        self.assertEqual(request("/2", "b"), 409)
        self.assertEqual(request("", "a"), 200)
        self.assertEqual(request("/2", "b"), 409)
        trial.status.return_value = {"phase": "waiting", "workers": [{}]}
        self.assertEqual(request("/2", "a"), 409)
        self.assertEqual(request("/2", "b"), 200)
        self.assertEqual(request("/2", "b"), 200)
        self.assertEqual(request("/3", "c"), 409)
        trial.status.return_value["workers"].append({})
        self.assertEqual(request("/3", "c"), 200)
        self.assertEqual(request("/4", "d"), 404)
        self.assertEqual(request("/3", "d"), 409)
        self.assertEqual(trial.permit.set.call_count, 2)

    def test_timeout_stops_owned_unit_and_reaps(self):
        proc = child("import time; time.sleep(60)")
        with patch("preset.subprocess.run") as stop:
            self.assertFalse(finish(proc, "test.service", timeout=0.05))
        self.assertEqual(stop.call_args.args[0], ["/usr/bin/systemctl", "--user", "stop", "test.service"])
        self.assertIsNotNone(proc.poll())

    @patch("preset.capacity")
    @patch("preset.stage")
    def test_bad_result_and_normal_eof(self, *_):
        with tempfile.TemporaryDirectory() as tmp:
            pending = Path(tmp) / "marker"
            script = """import sys, json
input()
print(json.dumps(dict(event="prepare", memory_mib=1)))
assert not sys.stdin.read()
print(json.dumps(dict(event="stop", cleaned=True)))
"""
            with patch("preset.marker", return_value=pending), patch("preset.launch", return_value=child(script)):
                trial = Trial(None)
                trial.run()
                result = trial.status()
                self.assertEqual(result["phase"], "failed")
                self.assertTrue(result["cleaned"])
                self.assertEqual(exit_code(result), 1)
                self.assertFalse(pending.exists())

    @patch("preset.capacity")
    @patch("preset.stage")
    def test_missing_ack_survives_restart(self, *_):
        with tempfile.TemporaryDirectory() as tmp:
            pending = Path(tmp) / "marker"
            with patch("preset.marker", return_value=pending), patch("preset.launch") as launch:
                launch.return_value = child("input(); print('{}')")
                for _ in range(2):
                    trial = Trial(None)
                    trial.run()
                    self.assertEqual(trial.status()["phase"], "blocked")
                    self.assertEqual(exit_code(trial.status()), 1)
                    self.assertTrue(pending.exists())
                launch.assert_called_once()


if __name__ == "__main__":
    unittest.main()
