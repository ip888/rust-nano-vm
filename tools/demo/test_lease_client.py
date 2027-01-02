from concurrent.futures import CancelledError
import hashlib
import threading
import time
import unittest
from unittest.mock import Mock, patch
from documents import InvoiceDriver
from uuid import uuid4

from admission import Admission, Busy, Host
from execution import Backend, Request, Result, Refused
from lease_client import Client, Lease, Stale


class LeaseTests(unittest.TestCase):
    def setUp(self):
        self.job = Request("batch", "invoice", "analyze", "stage", hashlib.sha256(b"test").hexdigest())
        self.lease = Lease(self.job, uuid4(), 1)
        self.store, self.driver = Mock(), Mock()
        for method in ("current", "started", "commit", "cancel"):
            getattr(self.store, method).return_value = True
        self.driver.before_input = None
        self.gate = Admission({"x": 192}, 1, 256, lambda: Host(4000, 5000, 4000, 0, 0))
        self.backend = Backend(self.driver, self.gate, "x")
        self.client = Client(self.backend, self.store)
        self.backend.prepare()
        self.stop = threading.Event()
        self.refused = Refused(dict(reason="fork_quota", retry_after_ms=10, retryable=True))
        self.addCleanup(self.closed)

    def closed(self):
        self.backend.cleanup()
        self.assertEqual(self.gate.used, 0)

    def send(self, lease=None):
        return self.client.submit(lease or self.lease, b"test", self.stop, time.monotonic()+2)

    def work(self, job, *args):
        self.client.before_input(job, "fork")
        return Result("fork", b"ok", 2, 1, 3)

    def test_reclaim_and_binding(self):
        for n in [0, True, -1, 2**63]:
            with self.assertRaises(ValueError):
                Lease(self.job, uuid4(), n)
        self.assertNotEqual(self.lease.attempt.key, Lease(self.job, self.lease.idempotency_key, 2).attempt.key)
        self.store.current.return_value = False
        with self.assertRaises(Stale):
            self.send()
        self.driver.run.assert_not_called()

    def test_429_then_dispatch(self):
        def run(*a):
            if self.driver.run.call_count == 1:
                raise self.refused
            return self.work(*a)
        self.driver.run.side_effect = run
        result, delays = self.send()
        self.assertEqual(delays, ["fork_quota"])
        self.store.started.assert_called_once_with(self.lease, "fork")
        self.store.commit.assert_called_once_with(self.lease, result, hashlib.sha256(b"ok").hexdigest())

    def test_cancel_between_refusals(self):
        self.driver.run.side_effect = self.refused
        self.stop.wait = lambda _: self.stop.set()
        with self.assertRaises(CancelledError):
            self.send()
        self.driver.run.assert_called_once()
        self.store.commit.assert_not_called()

    def test_pressure_bounded(self):
        self.stop.wait = Mock()
        with self.gate.reserve("x", time.monotonic()+5, self.stop):
            with self.assertRaises(Busy):
                self.send()
        self.assertEqual(self.stop.wait.call_count, 4)
        self.driver.run.assert_not_called()

    def test_refuse_stale_start(self):
        self.store.started.return_value = False
        self.driver.run.side_effect = self.work
        with self.assertRaises(Stale):
            self.send()
        self.store.commit.assert_not_called()

    def test_refuse_stale_completion(self):
        self.store.commit.return_value = False
        self.driver.run.side_effect = self.work
        with self.assertRaises(Stale):
            self.send()
        self.driver.run.assert_called_once()

    def test_never_retry_started(self):
        def run(*a):
            self.work(*a)
            raise Busy(self.refused.status)
        self.driver.run.side_effect = run
        with self.assertRaises(Busy):
            self.send()
        self.driver.run.assert_called_once()
        self.store.commit.assert_not_called()

    def test_cancel_terminal_before_interrupt(self):
        def run(*a):
            result = self.work(*a)
            self.assertTrue(self.client.cancel(self.lease))
            return result
        self.driver.run.side_effect = run
        with self.assertRaises(CancelledError):
            self.send()
        self.store.commit.assert_not_called()

    def test_missing_binding(self):
        self.driver.before_input = None
        with self.assertRaises(RuntimeError):
            self.send()
        self.driver.run.assert_not_called()

    def test_cancel_during_current(self):
        self.store.current.side_effect = lambda _: self.stop.set() or True
        with self.assertRaises(CancelledError):
            self.send()
        self.driver.run.assert_not_called()

    def test_no_input_if_cancelled_or_denied_after_fork(self):
        for cancel in [False, True]:
            calls = []
            def api(path, method="GET", *args, **kwargs):
                calls.append((path, method))
                if path == "/snapshots/1/fork":
                    return {"vm": {"id": 2}}
                if path == "/vms":
                    return {"vms": [{"id": 2, "state": "running"}]}
                if method != "DELETE":
                    self.fail(path)
            driver = InvoiceDriver(api, self.gate)
            backend = Backend(driver, self.gate, "x")
            client = Client(backend, self.store)
            payload = b"0.33 0.33 gear=0.10 bolt=0.20 cable=0.03"
            job = Request("run", "j", "s", "stage", hashlib.sha256(payload).hexdigest())
            def started(*_):
                if cancel:
                    self.stop.set()
                return cancel
            self.store.started.side_effect = started
            with patch("documents.warm", return_value=(1, {})), patch("documents.sync_clock"), \
                    patch("documents.read", return_value=b"worker"), patch("documents.wait_file", return_value=b"worker"):
                backend.prepare()
                with self.assertRaises(CancelledError if cancel else Stale):
                    client.submit(Lease(job, uuid4(), 1), payload, self.stop, time.monotonic()+5)
                self.assertEqual(calls, [("/snapshots/1/fork", "POST"), ("/vms", "GET"),
                                         ("/vms/2", "DELETE")])
                driver.snapshot = None
                with patch.object(driver, "cleanup"):
                    backend.cleanup()
        self.store.commit.assert_not_called()

    def test_invalid_deadline_never_claims(self):
        for value in (float("nan"), float("inf"), False, "soon"):
            with self.assertRaises(ValueError):
                self.client.submit(self.lease, b"test", self.stop, value)
        self.store.current.assert_not_called()
        self.driver.run.assert_not_called()

    def test_non_boolean_ownership_cannot_dispatch(self):
        for value in ("false", 1, {"error": "timeout"}, None):
            self.store.current.return_value = value
            with self.assertRaises(Stale):
                self.send()
        self.driver.run.assert_not_called()

    def test_malformed_started_response_fences_input(self):
        self.store.started.return_value = "f"
        self.driver.run.side_effect = self.work
        with self.assertRaises(Stale):
            self.send()
        self.store.commit.assert_not_called()

    def test_malformed_completion_is_not_a_receipt(self):
        self.store.commit.return_value = {"ok": False}
        self.driver.run.side_effect = self.work
        with self.assertRaises(Stale):
            self.send()
        self.driver.run.assert_called_once()

    def test_malformed_cancellation_does_not_interrupt(self):
        self.store.cancel.return_value = "false"
        with patch.object(self.backend, "cancel") as cancel:
            self.assertFalse(self.client.cancel(self.lease))
            cancel.assert_not_called()

    def test_non_boolean_retry_flag_never_replays(self):
        self.refused.status["retryable"] = "false"
        self.driver.run.side_effect = self.refused
        with self.assertRaises(Busy):
            self.send()
        self.driver.run.assert_called_once()
