import json
import tempfile
import threading
import unittest
from concurrent.futures import CancelledError
from pathlib import Path
from unittest.mock import Mock

from mixed_queue import Retryable, execute, load_jobs


class MixedQueue(unittest.TestCase):
    def setUp(self):
        self.jobs = load_jobs(Path(__file__).with_name("mixed.json"))
        self.cancel = threading.Event()

    def test_mixed_fixture_and_stable_summary(self):
        self.assertEqual(len(self.jobs), 50)
        self.assertEqual([j["template"] for j in self.jobs], ["go", "rust"] * 25)
        self.assertEqual([j["value"] for j in self.jobs], list(range(1, 51)))
        summary = execute(self.jobs[::-1], 4, 5, 1,
                          lambda job, *_: {"answer": job["value"]}, self.cancel)
        rows = summary.pop("results")
        self.assertEqual(summary, dict(workers=4, jobs=50, attempts=50,
                                       retries=0, succeeded=50, failed=0))
        self.assertEqual(rows, [dict(j, attempts=1, result={"answer": j["value"]})
                                for j in self.jobs])

    def test_strict_manifest(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / "input.json"
            valid = dict(count=2, templates=["go", "rust"])
            for change in ({"count": True}, {"count": 0}, {"count": 51},
                           {"templates": ["go", "unknown"]}, {"args": []}):
                path.write_text(json.dumps(valid | change))
                with self.assertRaises(ValueError):
                    load_jobs(path)
            path.write_text('{"count":1,"count":2,"templates":["go","rust"]}')
            with self.assertRaisesRegex(ValueError, "duplicate"):
                load_jobs(path)
            path.write_text(json.dumps(valid))
            self.assertEqual(load_jobs(path), self.jobs[:2])

    def test_catalogue_mix_is_explicit_and_periodic(self):
        sequence = ["go", "rust", "go", "rust", "python", "go", "rust", "go", "rust", "node"]
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / "catalogue.json"
            path.write_text(json.dumps(dict(count=50, templates=sequence)))
            jobs = load_jobs(path)
            summary = execute(jobs, 1, 5, 0, lambda *_: {}, self.cancel)
            self.assertEqual([row["template"] for row in summary["results"]], sequence * 5)
            path.write_text(json.dumps(dict(count=50, templates=sequence[::-1])))
            with self.assertRaises(ValueError):
                load_jobs(path)

    def test_invalid_dispatch_never_invokes(self):
        invoke = Mock()
        for jobs, workers, timeout, retries in (
                ([], 1, 1, 0), (self.jobs[:1] * 2, 1, 1, 0), (self.jobs, 50, 1, 0),
                (self.jobs, True, 1, 0), (self.jobs, 1, float("nan"), 0),
                (self.jobs, 1, 1, 2), ([self.jobs[0] | {"template": "other"}], 1, 1, 0)):
            with self.assertRaises(ValueError):
                execute(jobs, workers, timeout, retries, invoke, self.cancel)
        invoke.assert_not_called()

    def test_retry_replays_immutable_input_with_same_budget(self):
        calls = []

        def invoke(job, attempt, deadline, cancel):
            calls.append((job.copy(), attempt, deadline))
            if attempt == 1:
                job.clear()
                raise Retryable("safe failure")
            return {"verified": True}

        summary = execute(self.jobs[:1], 1, 5, 1, invoke, self.cancel)
        self.assertEqual(calls, [(self.jobs[0], n, calls[0][2]) for n in (1, 2)])
        self.assertEqual((summary["attempts"], summary["retries"], summary["succeeded"]),
                         (2, 1, 1))
        self.assertEqual(summary["results"][0]["attempts"], 2)

    def test_only_explicit_safe_failure_can_retry_once(self):
        for failure, retries, attempts in ((Retryable, 1, 2), (Retryable, 0, 1),
                                           (TimeoutError, 1, 1), (KeyboardInterrupt, 1, 1)):
            invoke = Mock(side_effect=failure)
            cancel = threading.Event()
            with self.assertRaises(failure):
                execute(self.jobs, 1, 5, retries, invoke, cancel)
            self.assertTrue(cancel.is_set())
            self.assertEqual(invoke.call_count, attempts)

    def test_failure_cancels_and_joins_peer_before_propagation(self):
        started, cleaned = threading.Event(), threading.Event()
        calls = []

        def invoke(job, attempt, deadline, cancel):
            calls.append(job["value"])
            if job["value"] == 1:
                self.assertTrue(started.wait(2))
                raise RuntimeError("validation failed")
            started.set()
            if cancel.wait(2):
                cleaned.set()
            raise CancelledError()

        with self.assertRaisesRegex(RuntimeError, "validation failed"):
            execute(self.jobs, 2, 5, 1, invoke, self.cancel)
        self.assertTrue(cleaned.is_set())
        self.assertCountEqual(calls, [1, 2])

    def test_deadline_signals_cleanup_and_rejects_late_success(self):
        def invoke(job, attempt, deadline, cancel):
            cancel.wait(2)
            return {}

        with self.assertRaises(TimeoutError):
            execute(self.jobs, 1, 0.03, 1, invoke, self.cancel)
        self.assertTrue(self.cancel.is_set())

    def test_cancel_during_last_job_drops_partial_success(self):
        def invoke(job, attempt, deadline, cancel):
            cancel.set()
            return {}

        with self.assertRaises(CancelledError):
            execute(self.jobs[:1], 1, 5, 0, invoke, self.cancel)

    def test_external_cancellation(self):
        invoke = Mock()
        self.cancel.set()
        with self.assertRaises(CancelledError):
            execute(self.jobs, 2, 5, 1, invoke, self.cancel)
        invoke.assert_not_called()
