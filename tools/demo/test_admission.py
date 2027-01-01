from concurrent.futures import CancelledError
from dataclasses import replace
import threading
from types import SimpleNamespace
from mixed import Fleet
from mixed_queue import execute
import unittest
from unittest.mock import Mock, patch

from admission import Admission, Busy, Host


class Limits(unittest.TestCase):
    def setUp(self):
        self.t = 1
        self.host = Host(3500, 5000, 3300, 0.1, 3)
        self.gate = Admission({"small": 192, "big": 384}, 2, 512, lambda: self.host,
                              clock=lambda: self.t)
        self.cancel = threading.Event()

    def reserve(self, name="small", wait=False):
        return self.gate.reserve(name, 10, self.cancel, wait=wait)

    def test_reservations_and_cleanup(self):
        self.assertEqual(self.gate.status("small")["available_slots"], 2)
        with self.reserve():
            with self.assertRaises(Busy) as busy, self.reserve("big"):
                self.fail()
            self.assertTrue(busy.exception.status["retryable"])
            self.assertEqual(busy.exception.status["reason"], "budget")
            with self.reserve():
                self.assertEqual(self.gate.status("small")["available_slots"], 0)
        self.assertEqual(self.gate.used, 0)

    def test_observed_peak_never_discounts_ram(self):
        for mib in (80, None, 210, 190):
            self.gate.observe("small", mib)
        status = self.gate.status("small")
        self.assertEqual((status["observed_peak_mib"], status["next_mib"]), (210, 274))
        self.assertEqual(status["available_slots"], 1)
        self.assertEqual(self.gate.status("big")["next_mib"], 448)

    def test_atomic_last_slot(self):
        ready = threading.Event()
        release = threading.Event()
        def occupy():
            with self.reserve("big"):
                ready.set()
                release.wait(3)
        thread = threading.Thread(target=occupy)
        thread.start()
        try:
            self.assertTrue(ready.wait(2))
            with self.assertRaises(Busy), self.reserve():
                self.fail()
        finally:
            release.set()
            thread.join()
        self.assertEqual(self.gate.active, 0)

    def test_pressure_requires_cooldown(self):
        for self.t, psi, expected in [(1, 1, 0), (2, 0.5, 0), (3, 0.6, 0),
                                      (4, 0.1, 0), (5, 0, 0), (6, 0.3, 2)]:
            self.host = replace(self.host, memory_full_avg10=psi)
            self.assertEqual(self.gate.status("small")["available_slots"], expected)

    def test_warm_template_waits_for_healthy_host(self):
        fleet = Fleet(None, SimpleNamespace(gate=self.gate), 3)
        self.host = replace(self.host, memory_full_avg10=1)
        def recover(seconds):
            self.assertEqual(self.gate.used, 0)
            self.t += seconds
            self.host = replace(self.host, memory_full_avg10=0.2)
        def prepare(lang, cancel):
            self.assertGreaterEqual(self.t, 3.5)
            self.assertEqual(self.gate.used, 256)
            return lang
        self.cancel.wait = recover
        fleet._prepare = prepare
        with patch("mixed.time.monotonic", return_value=self.t):
            self.assertEqual(fleet.prepare("small", self.cancel), "small")
        self.assertEqual(self.gate.deferrals, 1)
        self.assertEqual(self.gate.used, 0)

    def test_warm_template_pressure_timeout_and_cancel(self):
        fleet = Fleet(None, SimpleNamespace(gate=self.gate), 3)
        fleet._prepare = Mock()
        self.host = replace(self.host, memory_full_avg10=1)
        self.cancel.wait = lambda seconds: setattr(self, "t", self.t + seconds)
        with patch("mixed.time.monotonic", return_value=self.t), self.assertRaises(Busy):
            fleet.prepare("small", self.cancel)
        self.assertEqual(self.t, 46)
        self.cancel.wait = lambda seconds: self.cancel.set()
        with patch("mixed.time.monotonic", return_value=self.t), self.assertRaises(CancelledError):
            fleet.prepare("small", self.cancel)
        fleet._prepare.assert_not_called()
        self.assertFalse(self.gate.waiters)
        self.assertEqual(self.gate.used, 0)

    def test_backpressure_preserves_deadline(self):
        self.host = replace(self.host, disk_free_mib=1800)
        self.cancel.wait = Mock(side_effect=lambda _: setattr(self, "t", 11))
        with self.assertRaises(Busy) as error, self.reserve(wait=True):
            self.fail()
        self.assertEqual(error.exception.status["reason"], "disk")
        self.assertEqual(self.gate.deferrals, 1)
        self.assertEqual(self.gate.used, 0)

    def test_failure_and_cancel(self):
        with self.assertRaises(OSError), self.reserve():
            raise OSError("launch failed")
        self.cancel.set()
        with self.assertRaises(CancelledError), self.reserve():
            self.fail()
        self.assertEqual(self.gate.active, 0)

    def test_reserve_and_oom(self):
        self.host = replace(self.host, available_mib=1500)
        self.assertEqual(self.gate.status("small")["reason"], "ram")
        self.host = replace(self.host, available_mib=4000, swap_free_mib=4095)
        self.assertEqual(self.gate.status("small")["reason"], "pressure")
        self.host = replace(self.host, oom_kills=4)
        with self.assertRaises(RuntimeError):
            self.gate.status("small")

    def test_queue_reports_sustained_pressure_before_watchdog(self):
        gate = Admission({"small": 192, "go": 192}, 1, 256, lambda: self.host)
        fleet = Fleet(None, SimpleNamespace(gate=gate), 3)
        fleet.snapshots["go"] = 1
        def quota_wait(*_):
            self.host = replace(self.host, memory_full_avg10=2)
        fleet.admit = quota_wait
        with self.assertRaises(Busy) as caught:
            execute([dict(id="job-001", template="go", value=1)], 1, 0.5, 0,
                    fleet.invoke, self.cancel)
        self.assertEqual(caught.exception.status["reason"], "pressure")
        self.assertEqual(gate.active, 0)

    def test_invalid_config(self):
        for workers, mib in [(True, 512), (8, 1024), (2, False), (1, -100)]:
            with self.assertRaises(ValueError):
                Admission({"small": 192}, workers, mib, lambda: self.host)

    def test_growth_and_stale_holder_never_auto_released(self):
        with self.reserve():
            self.gate.observe("small", 225)
            self.assertEqual(self.gate.used, 289)
            self.t = 11
            status = self.gate.status("small")
            self.assertEqual((status["stale_reservations"], status["reserved_mib"]), (1, 289))
            self.assertEqual(status["available_slots"], 0)
        self.assertEqual(self.gate.used, 0)
        self.assertEqual(self.gate.status("small")["stale_reservations"], 0)

    def test_two_bypasses_then_drain(self):
        holder = self.reserve()
        with holder:
            def during(_):
                for i in range(2):
                    with self.reserve():
                        self.assertEqual(self.gate.active, 2)
                with self.assertRaises(Busy) as caught, self.reserve():
                    self.fail()
                self.assertEqual(caught.exception.status["reason"], "turn")
                holder.__exit__(None, None, None)
                self.assertEqual(self.gate.status("small")["available_slots"], 0)
            self.gate._park = lambda *args: during(None)
            with self.reserve("big", wait=True):
                self.assertEqual(self.gate.used, 448)
        self.assertEqual(self.gate.status("small")["waiting"], 0)

    def test_infeasible_waiter_and_cancellation(self):
        self.host = replace(self.host, disk_free_mib=2050)
        def during(_):
            for _ in range(4):
                with self.reserve():
                    self.assertEqual(self.gate.active, 1)
            self.cancel.set()
        self.cancel.wait = Mock(side_effect=during)
        with self.assertRaises(CancelledError), self.reserve("big", wait=True):
            self.fail()
        self.assertEqual(self.gate.status("small")["waiting"], 0)

    def test_wait_limit_and_exception_release(self):
        self.host = replace(self.host, swap_free_mib=1)
        def nested(_):
            with self.reserve(wait=True):
                self.fail()
        self.cancel.wait = Mock(side_effect=nested)
        with self.assertRaises(Busy) as caught, self.reserve(wait=True):
            self.fail()
        self.assertEqual(caught.exception.status["reason"], "wait_limit")
        self.assertEqual(caught.exception.status["waiting"], 4)
        self.assertEqual(self.gate.status("small")["waiting"], 0)
        with self.assertRaises(ValueError), self.gate.reserve("small", float("nan"), self.cancel):
            self.fail()

    def test_deadline_during_second_host_sample(self):
        self.host = replace(self.host, disk_free_mib=1800)
        def slow():
            self.t = 11
            return self.host
        self.cancel.wait = Mock(side_effect=lambda _: setattr(self.gate, "read", slow))
        with self.assertRaises(Busy) as error, self.reserve(wait=True):
            self.fail()
        self.assertEqual(error.exception.status["reason"], "disk")
        self.assertFalse(self.gate.waiters)

    def test_holder_uses_execution_deadline(self):
        with self.gate.reserve("small", 5, self.cancel, job_deadline=30):
            self.t = 6
            self.assertEqual(self.gate.status("big")["stale_reservations"], 0)
            self.t = 30
            self.assertEqual(self.gate.status("big")["stale_reservations"], 1)

    def test_expired_after_quota_wait(self):
        fleet = Fleet(None, SimpleNamespace(gate=self.gate), 3)
        fleet.snapshots["go"] = 1
        fleet.admit = Mock()
        with self.assertRaises(TimeoutError):
            fleet.invoke(dict(template="go"), 1, 0, self.cancel)
        fleet.admit.assert_called_once()

    def test_release_before_park_wakes_and_resamples_pressure(self):
        with self.reserve() as _:
            holder = next(iter(self.gate.holders))
            first = self.gate.changed
            def release(changed, cancel, seconds):
                self.assertIs(changed, first)
                # Signal a queue change before wait begins. Neither a wake
                # nor a stale sample is permission to launch.
                with self.gate.lock:
                    self.gate._notify()
                self.assertTrue(changed.is_set())
                self.assertFalse(self.gate.changed.is_set())
                self.host = replace(self.host, memory_full_avg10=2)
            self.gate._park = release
            self.cancel.wait = lambda _: self.cancel.set()
            with self.assertRaises(CancelledError), self.reserve("big", wait=True):
                self.fail()
            self.assertIn(holder, self.gate.holders)
            self.assertTrue(self.gate.paused)
            self.assertFalse(self.gate.waiters)

    def test_release_wakes_waiter_without_losing_its_turn(self):
        holder = self.reserve()
        with holder:
            def release(changed, cancel, seconds):
                holder.__exit__(None, None, None)
                self.assertTrue(changed.is_set())
                self.assertEqual(self.gate.status("small")["reason"], "turn")
            self.gate._park = release
            with self.reserve("big", wait=True):
                self.assertEqual(self.gate.used, 448)
        self.assertFalse(self.gate.waiters)
        self.assertFalse(self.gate.holders)

    def test_cancel_during_local_wait(self):
        def cancel(timeout):
            self.cancel.set()
            return False
        self.gate.changed.wait = cancel
        with self.reserve():
            with self.assertRaises(CancelledError), self.reserve("big", wait=True):
                self.fail()
        self.assertFalse(self.gate.waiters)

    def test_growth_beyond_total_budget_does_not_wait_or_retry(self):
        self.gate.observe("small", 460)
        self.cancel.wait = Mock(side_effect=AssertionError("unexpected retry"))
        for wait in (False, True):
            with self.assertRaises(Busy) as caught, self.reserve(wait=wait):
                self.fail()
            state = caught.exception.status
            self.assertEqual(state["reason"], "budget")
            self.assertFalse(state["retryable"])
            self.assertEqual(state["retry_after_ms"], 0)
            self.assertFalse(self.gate.waiters)
        self.assertFalse(self.gate.status("small")["retryable"])

    def test_document_batch_propagates_permanent_refusal_once(self):
        from documents import batch
        backend = Mock()
        backend.submit.side_effect = Busy(dict(reason="budget", retryable=False, retry_after_ms=0))
        with self.assertRaises(Busy):
            batch(backend, 1, 1, "stage", "batch")
        backend.submit.assert_called_once()
