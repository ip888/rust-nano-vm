from concurrent.futures import CancelledError
import io
import threading
import time
import unittest
from types import SimpleNamespace
from unittest.mock import patch
from urllib.error import HTTPError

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

    def attempt(self, fail_delete=False, fail_work=False):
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

    def test_one_fresh_guest(self):
        self.assertEqual(self.attempt()["total"], 2750)
        self.assertEqual(self.deleted, ["/vms/12"])

    def test_retry_requires_teardown(self):
        with self.assertRaises(Retryable):
            self.attempt(fail_work=True)
        self.assertEqual(self.deleted, ["/vms/12"])
        with self.assertRaisesRegex(RuntimeError, "refused delete"):
            self.attempt(fail_work=True, fail_delete=True)
