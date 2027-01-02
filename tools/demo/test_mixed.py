from concurrent.futures import CancelledError
import io
import threading
import time
import unittest
from types import SimpleNamespace
from unittest.mock import patch
from urllib.error import HTTPError

from admission import Admission, Host
from mixed import Fleet, document, verify, remaining
from mixed_queue import Retryable

SEED = "a" * 32
ROW = dict(fixture="WarmSeed", seed=SEED, nonce="b"*32, count=1)
GO = {"template": "go", "id": "job-025", "value": 25}


class MixedWork(unittest.TestCase):
    def test_rules_and_wrong_outputs(self):
        for value, cents in [(1, 125), (24, 3000), (25, 2750), (50, 5500)]:
            job = dict(GO, value=value)
            row = dict(ROW, units=value, total=cents)
            self.assertEqual(verify(job, row, SEED, set()), cents)
            for bad in [dict(total=0), dict(units=99), dict(count=2), dict(seed="wrong")]:
                with self.assertRaises(RuntimeError):
                    verify(job, dict(row, **bad), SEED, set())
        self.assertEqual(document(2), [2, 20, 102])
        self.assertEqual(verify(dict(template="rust", value=2),
                                dict(ROW, total=124), SEED, set()), 124)

    def test_expired(self):
        with self.assertRaises(TimeoutError):
            remaining(time.monotonic()-1, threading.Event())

    def attempt(self, fail_delete=False, fail_work=False, expected_timeout=None):
        def api(path, method="GET", **kwargs):
            if method == "DELETE":
                self.deleted.append(path)
                if fail_delete:
                    raise RuntimeError("refused delete")
            elif path == "/snapshots/8/fork":
                return {"vm": {"id": 12}}
            elif path == "/vms":
                return {"vms": [{"id": 12, "state": "running"}, {"id": 13, "state": "created"}]}
            elif path.endswith("/fork_id"):
                return {"content": list(b"fresh")}
            elif path.endswith("/8080"):
                return dict(ROW, count=0, nonce="c"*32)
            elif path.endswith("/quote/25"):
                if expected_timeout is not None:
                    self.assertEqual(kwargs["timeout"], expected_timeout)
                if fail_work:
                    raise HTTPError(path, 503, "unavailable", {}, None)
                return dict(ROW, total=2750, units=25)
            else:
                self.fail(path)
        fleet = Fleet(api, SimpleNamespace(output=None, workers=1), 0)
        fleet.snapshots = {"go": 8}
        fleet.seeds = {"go": SEED}
        fleet.start = 0
        self.deleted = []
        with patch("mixed.headroom"), patch("mixed.oom_count", return_value=0), patch("mixed.sync_clock"):
            return fleet.invoke(GO, 1, time.monotonic()+2, threading.Event())

    def test_typed_transport_error_after_submit_does_not_replay(self):
        calls = []

        def api(path, method="GET", body=None, **kwargs):
            calls.append(path)
            if path == "/snapshots/8/fork":
                return {"vm": {"id": 12}}
            if path == "/vms":
                return {"vms": [{"id": 12, "state": "running"}]}
            if path.endswith("/fork_id") or "fork-ack" in path:
                return {"content": list(b"fresh")}
            if path.endswith("/files"):
                return {"bytes": len(body["content"])}
            if path.endswith("/exec"):
                return {"exit_code": 0}
            if method == "DELETE":
                return
            self.assertIn("out1", path)
            self.assertIn("probe_v1=true", path)
            self.assertLessEqual(kwargs["timeout"], 2)
            raise HTTPError(path, 502, "guest transport", {}, io.BytesIO(b"{}"))

        fleet = Fleet(api, SimpleNamespace(output=None, workers=1), 0)
        fleet.snapshots = {"rust": 8}
        fleet.start = 0
        with patch("mixed.headroom"), patch("mixed.oom_count", return_value=0), \
                patch("mixed.sync_clock"), patch("mixed.probe", return_value=dict(ROW, count=0)), \
                self.assertRaises(HTTPError) as failure:
            fleet.invoke(dict(GO, template="rust"), 1, time.monotonic()+2, threading.Event())
        failure.exception.close()
        self.assertEqual(sum("out1" in path for path in calls), 1)
        self.assertEqual(calls[-1], "/vms/12")
        self.assertEqual(fleet.active, 0)

    def test_quota_backoff_is_shared_and_cancellable(self):
        fleet = Fleet(None, None, 0)
        fleet.snapshots["go"] = 6
        def refuse(path, method):
            raise HTTPError(path, 429, "quota", {"Retry-After": "1"},
                            io.BytesIO(b'{"error":{"code":"fork_quota_exceeded"}}'))
        event = threading.Event()
        with self.assertRaises(Retryable):
            fleet.fork(refuse, GO, time.monotonic()+3, event)
        self.assertEqual(fleet.quota_refusals, 1)
        self.assertEqual(fleet.forks, 0)
        self.assertGreater(fleet.resume_at, time.monotonic())
        with self.assertRaises(TimeoutError):
            fleet.admit(time.monotonic()+0.01, event)
        event.set()
        with self.assertRaises(CancelledError):
            fleet.admit(time.monotonic()+1, event)

    def queued_pause(self, on_pause):
        event = threading.Event()
        gate = Admission({"go": 192}, 1, 256, lambda: Host(3500, 5000, 3300, 0, 0))
        fleet = Fleet(None, SimpleNamespace(gate=gate), 0)
        fleet.snapshots["go"] = 1
        calls = []
        def invoke(job, attempt, deadline, cancel):
            calls.append(attempt)
            self.assertEqual(gate.active, 1)
            if len(calls) == 1:
                fleet.resume_at = time.monotonic() + 10
                fleet.fork(self.fail, job, deadline, cancel)
            return {}
        def pause(delay):
            self.assertEqual(gate.used, 0)
            self.assertLessEqual(delay, 5)
            fleet.resume_at = 0
            on_pause(event)
        fleet._invoke = invoke
        event.wait = pause
        try:
            result = fleet.invoke(GO, 2, time.monotonic()+30, event)
            self.assertEqual(calls, [2, 2])
            self.assertIn("admission_us", result)
            self.assertEqual(fleet.quota_refusals, 0)
        finally:
            self.assertEqual(gate.used, 0)
            self.assertFalse(gate.waiters)

    def test_peer_quota_pause_keeps_last_attempt(self):
        self.queued_pause(lambda event: None)

    def test_peer_quota_pause_is_cancellable(self):
        with self.assertRaises(CancelledError):
            self.queued_pause(lambda event: event.set())

    def test_catalogue_work_is_not_polled(self):
        calls = []
        def api(path):
            calls.append(path)
            if len(calls) == 1:
                raise HTTPError(path, 502, "lost response", {}, None)
            self.fail("retried stateful work in the same guest")
        with self.assertRaises(HTTPError) as error:
            Fleet(api, None, 0).work(api, 3, dict(GO, template="node"),
                                     time.monotonic()+1, threading.Event())
        error.exception.close()
        self.assertEqual(calls, ["/vms/3/ports/8080"])

    def test_http_timeout_still_comes_from_remaining_budget(self):
        # HTTP calls inherit the helper's policy, with no second independent cap.
        with patch("mixed.remaining", return_value=40):
            self.assertEqual(self.attempt(expected_timeout=40)["total"], 2750)

    def test_one_fresh_guest(self):
        self.assertEqual(self.attempt()["total"], 2750)
        self.assertEqual(self.deleted, ["/vms/12"])

    def test_retry_requires_teardown(self):
        with self.assertRaises(Retryable):
            self.attempt(fail_work=True)
        self.assertEqual(self.deleted, ["/vms/12"])
        with self.assertRaisesRegex(RuntimeError, "refused delete"):
            self.attempt(fail_work=True, fail_delete=True)
