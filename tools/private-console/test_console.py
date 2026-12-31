import http.client
import json
from pathlib import Path
import tempfile
import threading
import time
import unittest
from unittest.mock import Mock, patch

from console import Access, Local
from preset import CapacityError, Trial, read


class Controls(unittest.TestCase):
    def setUp(self):
        self.trial = Mock()
        self.trial.status.return_value = {"phase": "idle"}
        self.access = Access(self.trial)

    def claim(self):
        code = self.access.code
        status, data = self.access.post("/claim", code, "", "")
        self.assertEqual(status, 200)
        self.assertEqual(self.access.post("/claim", code, "", "")[0], 403)
        return data["session"], data["csrf"]

    def test_only_one_run_and_one_preset(self):
        creds = self.claim()
        for path, session, csrf, expected in [
            ("/run/rust", "other", creds[1], 403), ("/status", creds[0], "", 403),
            ("/run/go", *creds, 404), ("/run/rust?workers=99", *creds, 404),
            ("/run/rust", *creds, 400)]:
            self.assertEqual(self.access.post(path, session, csrf, "")[0], expected)
        self.trial.start.assert_not_called()
        for _ in range(2):
            self.assertEqual(self.access.post("/run/rust", *creds, "1"*32)[0], 200)
        self.assertEqual(self.access.post("/run/rust", *creds, "2"*32)[0], 409)
        self.trial.start.assert_called_once()
        self.assertEqual(self.access.post("/stop", *creds, "")[0], 202)
        self.trial.cancel.set.assert_called_once()
        self.assertEqual(self.access.post("/status", *creds, "")[0], 410)

    def test_first_request_freezes_workload(self):
        creds = self.claim()
        self.assertEqual(self.access.post("/run/smoke", *creds, "1"*32)[0], 200)
        self.assertEqual(self.access.post("/run/smoke", *creds, "1"*32)[0], 200)
        self.trial.status.return_value = dict(phase="waiting", workers=[{}])
        for path in ("/run/rust/2", "/run/pair", "/run/rust"):
            self.assertEqual(self.access.post(path, *creds, "2"*32)[0], 409)
        self.trial.start.assert_called_once_with(1)
        self.trial.permit.set.assert_not_called()

    def test_authenticated_capacity(self):
        with patch("console.capacity", side_effect=OSError):
            self.assertEqual(self.access.post("/status", "", "", "")[0], 403)
            code, state = self.access.post("/status", *self.claim(), "")
            self.assertEqual(code, 200)
            self.assertEqual(state["capacity"], {"slots": 0})

    def test_expiry_and_wrong_session(self):
        creds = self.claim()
        other = Access(self.trial)
        self.assertEqual(other.post("/status", *creds, "")[0], 403)
        self.access.idle = time.monotonic()-1
        self.assertEqual(self.access.post("/run/rust", *creds, "1"*32)[0], 410)
        self.trial.start.assert_not_called()

    def test_expired_or_changed_digest_cannot_launch(self):
        with tempfile.TemporaryDirectory() as source, patch("preset.subprocess.Popen") as launch:
            root = Path(source)
            (root / "SHA256SUMS").write_text("bad")
            trial = Trial(root)
            trial.run()
            self.assertEqual(trial.status()["phase"], "blocked")
            self.assertFalse(trial.status()["cleaned"])
            launch.assert_not_called()
            (root / "link").symlink_to(root / "SHA256SUMS")
            with self.assertRaises(ValueError):
                read(root / "link", "bad", 4096)

    def test_cleanup_failure_stays_blocked(self):
        with patch("preset.stage", side_effect=OSError("no space")):
            trial = Trial(None)
            trial.start()
            trial.close()
            self.assertEqual(trial.status()["phase"], "blocked")
            before = trial.thread
            trial.start()
            self.assertIs(trial.thread, before)

    def test_origin_host_and_framing(self):
        with Local(self.trial) as server:
            server.access = self.access
            origin = "http://" + server.host
            auth = "Bearer " + self.access.code
            for extra, expected in [({"Host": "example.invalid"}, 403), ({"Origin": "null"}, 403),
                                    ({"Content-Length": "99"}, 403), ({"Transfer-Encoding": "chunked"}, 403),
                                    ({"Authorization": "Bearer wrong"}, 403), ({}, 200)]:
                thread = threading.Thread(target=server.handle_request)
                thread.start()
                conn = http.client.HTTPConnection(server.host, timeout=3)
                try:
                    conn.request("POST", "/claim", headers={"Origin": origin, "Authorization": auth, **extra})
                    response = conn.getresponse()
                    self.assertEqual(response.status, expected)
                    self.assertEqual(response.getheader("Cache-Control"), "no-store")
                    self.assertIsNone(response.getheader("Access-Control-Allow-Origin"))
                    self.assertEqual(bool(json.loads(response.read())), expected == 200)
                finally:
                    conn.close()
                    thread.join(3)
            self.trial.start.assert_not_called()


class Capacity(unittest.TestCase):
    def test_slot_includes_worker_and_reports_reason(self):
        trial = Mock()
        trial.status.return_value = dict(phase="idle")
        access = Access(trial)
        _, auth = access.post("/claim", access.code, "", "")
        for ram, disk, swap, psi, reason in [
            (1606, 2006, 4096, 0.99, None),
            (1605, 2006, 4096, 0, "ram"),
            (1606, 2005, 4096, 0, "disk"),
            (1606, 2006, 4095, 0, "swap"),
            (1606, 2006, 4096, 1, "pressure"),
        ]:
            info = f"MemAvailable: {ram * 1024} kB\nSwapFree: {swap * 1024} kB"
            with patch("preset.Path.read_text", side_effect=[info, f"full avg10={psi}"]), \
                    patch("preset.shutil.disk_usage", return_value=Mock(free=disk * 2**20)), \
                    patch("console.marker") as marker:
                marker.return_value.exists.return_value = False
                status, row = access.post("/status", auth["session"], auth["csrf"], "")
                self.assertEqual(status, 200)
                self.assertEqual(row["capacity"].get("reason"), reason)
                self.assertEqual(row["capacity"]["slots"], int(reason is None))
        trial.start.assert_not_called()

    def test_terminal_reason_survives_recovery(self):
        for message, code in [("disk", "disk"), ("/private/example", "unknown")]:
            trial = Trial(None)
            with patch("preset.stage"), patch("preset.capacity", side_effect=CapacityError(message)):
                trial.run()
            access = Access(trial)
            _, auth = access.post("/claim", access.code, "", "")
            with patch("console.capacity", return_value={"available_mib": 4096}):
                _, row = access.post("/status", auth["session"], auth["csrf"], "")
            self.assertEqual(row["refusal"], code)
            self.assertEqual(row["capacity"], {"slots": 0, "available_mib": 4096})


if __name__ == "__main__":
    unittest.main()
