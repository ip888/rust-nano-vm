from concurrent.futures import CancelledError, ThreadPoolExecutor
from dataclasses import replace
import hashlib
import threading
import time
import unittest
from unittest.mock import Mock

from admission import Admission, Busy, Host
from execution import Backend, Request, Result


DATA = b"input"
JOB = Request("run", "doc", "check", "stage", hashlib.sha256(DATA).hexdigest())
GOOD = Result("worker", b"reply", 2, 1, 3)


class Execution(unittest.TestCase):
    def setUp(self):
        self.host = Host(3500, 5000, 3300, 0.1, 1)
        self.driver = Mock()
        self.driver.run.return_value = GOOD
        self.backend = self.open()

    def open(self):
        gate = Admission({"sample": 192}, 2, 512, lambda: self.host)
        backend = Backend(self.driver, gate, "sample", 2)
        backend.prepare()
        return backend

    def test_replay_conflict_and_result(self):
        b = self.backend
        self.assertEqual(b.submit(JOB, DATA), b.submit(JOB, DATA))
        self.driver.run.assert_called_once()
        self.assertEqual(b.status(JOB.key)["state"], "verified")
        self.assertEqual(b.result(JOB.key), GOOD)
        with self.assertRaises(ValueError):
            b.submit(replace(JOB, operation="pipeline"), DATA)
        b.cleanup()
        b.cleanup()
        self.driver.cleanup.assert_called_once()
        self.assertEqual(b.status()["capacity"]["available_slots"], 0)

    def test_exhaustion_and_identity(self):
        b = self.backend
        b.submit(JOB, DATA)
        with self.assertRaisesRegex(RuntimeError, "repeated worker"):
            b.submit(replace(JOB, job_id="other"), DATA)
        self.assertEqual(b.status()["state"], "failed")
        b.cleanup()

    def test_busy_means_no_dispatch(self):
        self.host = replace(self.host, disk_free_mib=1200)
        with self.assertRaises(Busy):
            self.backend.submit(JOB, DATA)
        self.driver.run.assert_not_called()
        self.host = replace(self.host, disk_free_mib=3000)
        self.backend.submit(JOB, DATA)
        self.assertEqual(self.backend.status()["remaining"], 1)

    def test_cancel_running_and_restart(self):
        barrier = threading.Event()
        def running(request, data, deadline, cancel):
            barrier.set()
            cancel.wait(2)
            return GOOD
        self.driver.run.side_effect = running
        b = self.backend
        with ThreadPoolExecutor(1) as pool:
            future = pool.submit(b.submit, JOB, DATA)
            self.assertTrue(barrier.wait(1))
            self.assertEqual(b.status(JOB.key)["state"], "running")
            with self.assertRaises(RuntimeError):
                b.cleanup()
            with self.assertRaises(RuntimeError):
                b.submit(JOB, DATA)
            self.assertTrue(b.cancel(JOB.key))
            with self.assertRaises(CancelledError):
                future.result(timeout=1)
        self.assertEqual(b.status(JOB.key)["state"], "cancelled")
        self.assertEqual(b.gate.used, 0)
        b.cleanup()
        self.driver.run.side_effect = None
        self.assertEqual(self.open().submit(JOB, DATA), GOOD)

    def test_timeout_after_driver_returns(self):
        self.driver.run.side_effect = lambda *a: time.sleep(0.02) or GOOD
        with self.assertRaises(TimeoutError):
            self.backend.submit(replace(JOB, timeout_ms=5), DATA)
        self.assertEqual(self.backend.status(JOB.key)["state"], "timeout")
        self.assertEqual(self.backend.gate.used, 0)

    def test_corrupt_input_and_validation(self):
        for change in [dict(job_id="a b"), dict(timeout_ms=True), dict(input_sha256=""),
                       dict(version=2), dict(operation="shell")]:
            with self.assertRaises(ValueError):
                replace(JOB, **change)
        with self.assertRaises(ValueError):
            self.backend.submit(JOB, b"corrupted")
        self.driver.run.assert_not_called()

    def test_cleanup_failure_is_terminal(self):
        self.driver.cleanup.side_effect = OSError("failed cleanup")
        with self.assertRaises(OSError):
            self.backend.cleanup()
        with self.assertRaises(RuntimeError):
            self.backend.submit(JOB, DATA)

    def test_pre_dispatch_quota_and_ambiguous_failure(self):
        from documents import InvoiceDriver, fixtures
        from execution import Refused
        from urllib.error import HTTPError
        import io
        payload = next(fixtures(1)).document().encode()
        job = replace(JOB, input_sha256=hashlib.sha256(payload).hexdigest())
        api = Mock()
        def error(code):
            return HTTPError("local", 429, "", {"Retry-After": "2"},
                             io.BytesIO(b'{"error":{"code":"' + code + b'"}}'))
        api.side_effect = [error(b"fork_quota_exceeded"), error(b"unexpected")]
        b = self.backend
        b.driver = InvoiceDriver(api, b.gate)
        with self.assertRaises(Refused) as exc:
            b.submit(job, payload)
        self.assertEqual(exc.exception.status["retry_after_ms"], 2000)
        self.assertEqual(b.gate.used, 0)
        with self.assertRaises(TimeoutError):
            b.submit(job, payload, deadline=time.monotonic()-1)
        self.assertEqual(api.call_count, 1)
        other = self.open()
        other.driver = InvoiceDriver(api, other.gate)
        with self.assertRaisesRegex(RuntimeError, "unexpected rate"):
            other.submit(job, payload)
        self.assertEqual(other.status()["state"], "failed")

    def test_runtime_manifest(self):
        from documents import verify_runtime, RUNTIME
        from tempfile import TemporaryDirectory
        from pathlib import Path
        with TemporaryDirectory() as d:
            root = Path(d)
            names = sorted(RUNTIME)
            for name in names:
                (root / name).write_bytes(DATA)
            manifest = root / "SHA256SUMS"
            lines = [JOB.input_sha256 + "  " + n + "\n" for n in names]
            for invalid in (lines[:-1], lines + lines[:1]):
                manifest.write_text("".join(invalid))
                with self.assertRaises(RuntimeError):
                    verify_runtime(root)
            manifest.write_text("".join(lines))
            verify_runtime(root)
            (root / names[0]).write_bytes(b"other")
            with self.assertRaises(RuntimeError):
                verify_runtime(root)

    def test_large_sessions_without_vms(self):
        class Echo:
            def prepare(self):
                self.counter = 0

            def run(self, job, data, deadline, cancel):
                self.counter += 1
                return replace(GOOD, worker_id=str(self.counter), output=data)

            def cleanup(self):
                pass

        for count in (100, 200, 1000, 5000):
            driver = Echo()
            b = Backend(driver, self.backend.gate, "sample", count)
            b.prepare()
            for index in range(count):
                data = str(index).encode()
                job = replace(JOB, job_id=str(index), input_sha256=hashlib.sha256(data).hexdigest())
                self.assertEqual(b.submit(job, data).output, data)
                self.assertEqual(b.submit(job, data), b.result(job.key))
            self.assertEqual(driver.counter, count)
            self.assertEqual(b.status()["capacity"]["available_slots"], 0)
            with self.assertRaises(RuntimeError):
                b.submit(JOB, DATA)
            b.cleanup()
