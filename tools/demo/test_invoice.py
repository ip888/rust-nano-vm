"""Offline tests for the synthetic controller. No host or guest workload is launched."""
import json
import sqlite3
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import invoice


class Pipeline(unittest.TestCase):
    def setUp(self):
        self.db = sqlite3.connect(":memory:")
        self.addCleanup(self.db.close)
        self.docs = list(invoice.fixtures(6))

    def test_fixed_scale_oracle(self):
        self.assertEqual(self.docs[0].expected(), (3, 33, 0, 0, 0))
        self.assertEqual(self.docs[1].expected(), (3, 133, 1, 0, 0))
        self.assertEqual(self.docs[2].expected(), (3, 40, 0, 1, 1))
        self.assertEqual(len(set(d.run_id for d in self.docs)), 6)

    def test_revision_reuses_run_but_gets_a_new_stage_and_one_sink_effect(self):
        waves = []

        def dispatch(wave):
            waves.append(wave)
            return [(2, 30, 1, 1, 0) if i == self.docs[0] and not r else i.expected()
                    for i, r in wave]

        counts = invoice.pipeline(self.db, self.docs, 2, dispatch)
        self.assertEqual(counts, dict(completed=6, revisions=1, sum_cents=1012, flagged=4))
        self.assertEqual([len(wave) for wave in waves], [2, 2, 2, 1])
        self.assertEqual(waves[-1], [(self.docs[0], 1)])
        doc = self.docs[0]
        invoice.checkpoint(self.db, doc.run_id, "local-sink", doc.expected())
        with self.assertRaisesRegex(RuntimeError, "conflicting"):
            invoice.checkpoint(self.db, doc.run_id, "local-sink", [0])
        rows = self.db.execute("SELECT data FROM ledger WHERE stage_id='local-sink'").fetchall()
        self.assertEqual(len(rows), 6)

    def test_repeated_omissions_stop_without_publishing(self):
        with self.assertRaisesRegex(RuntimeError, "revision limit"):
            invoice.pipeline(self.db, self.docs[:1], 1, lambda _: [(2, 30, 1, 1, 0)])
        stages = {r[0] for r in self.db.execute("SELECT stage_id FROM ledger")}
        self.assertIn("review-2", stages)
        self.assertNotIn("dispatch-3", stages)
        self.assertNotIn("local-sink", stages)

    def test_bad_arithmetic_fails_closed(self):
        with self.assertRaisesRegex(RuntimeError, "incorrect sum"):
            invoice.pipeline(self.db, self.docs[:1], 1, lambda _: [(3, 32, 0, 0, 0)])
        self.assertFalse(self.db.execute("SELECT 1 FROM ledger WHERE stage_id='local-sink'").fetchall())

    def test_discard_stale_or_misrouted_reply(self):
        binding = ["r", "analyze-0", "ticket", "child"]
        reply = b"r analyze-0 ticket child 3 33 0 0 0"
        self.assertEqual(invoice.response(reply, binding), self.docs[0].expected())
        for value in binding:
            with self.assertRaisesRegex(RuntimeError, "wrong run"):
                invoice.response(reply.replace(value.encode(), b"wrong", 1), binding)

    def test_cancel_leaves_dispatch_record(self):
        def abort(_):
            raise KeyboardInterrupt()
        with self.assertRaises(KeyboardInterrupt):
            invoice.pipeline(self.db, self.docs[:1], 1, abort)
        self.assertEqual([r[0] for r in self.db.execute("SELECT stage_id FROM ledger ORDER BY rowid")],
                         ["ingest", "dispatch-0"])


class Transport(unittest.TestCase):
    def setUp(self):
        self.db = sqlite3.connect(":memory:")
        self.addCleanup(self.db.close)
        self.active = {}
        self.serial = 0
        self.ack = None
        self.suffix = ""
        for name in ("headroom", "sync_clock", "memory_sample", "oom_count", "warm"):
            p = patch.object(invoice, name, return_value={"warm": (1, {}), "oom_count": 0}.get(name))
            p.start()
            self.addCleanup(p.stop)

    def api(self, path, method="GET", body=None, *, timeout=None, deadline=None, cancel=None):
        if timeout is not None:
            from urllib.parse import parse_qs
            query = parse_qs(path.split("?", 1)[1])
            self.assertEqual(query["probe_v1"], ["true"])
            self.assertGreater(timeout, 0)
            path = path.split("?")[0] + "?path=" + query["path"][0]
        if path == "/snapshots/1/fork":
            self.serial += 1
            self.active[self.serial] = None
            return {"vm": {"id": self.serial}}
        if path == "/vms":
            return {"vms": [{"id": n} for n in self.active]}
        if path == "/snapshots":
            return {"snapshots": []}
        if path == "/snapshots/1" and method == "DELETE":
            return
        vm = int(path.split("/")[2])
        if method == "DELETE":
            del self.active[vm]
        elif path.endswith("/fork_id") or path.endswith("/fork-ack"):
            identity = self.ack if self.ack and path.endswith("/fork-ack") else str(vm)
            if path.endswith("/fork_id"):
                identity += self.suffix
            return {"content": list(identity.encode())}
        elif path.endswith("/files") and method == "POST":
            self.assertIsNone(self.active[vm])
            request = bytes(body["content"])
            self.assertEqual(request.count(b"\n"), 1)
            self.assertTrue(request.endswith(b"\n"))
            fields = request.decode().split()
            result = "2 30 1 1 0" if fields[4] == "omit" else "3 33 0 0 0"
            self.active[vm] = (" ".join(fields[:4]) + " " + result).encode()
            return {"bytes": len(body["content"])}
        elif path.endswith("/result"):
            return {"content": list(self.active[vm])}
        else:
            self.fail(path)

    def exercise(self):
        args = SimpleNamespace(jobs=1, workers=1, output=None)
        return invoice.exercise(self.api, "invoice", 192, args, 0, self.db)

    @patch("invoice.secrets.token_hex", side_effect=["batch", "one-use-A", "one-use-B"])
    def test_fresh_clone_for_revision_and_no_tickets_in_records(self, _):
        result = self.exercise()
        self.assertEqual(result["forks"], 2)
        self.assertEqual(result["completed"], 1)
        self.assertFalse(self.active)
        self.assertNotIn("one-use", json.dumps(result) + "".join(self.db.iterdump()))

    def test_newline_terminated_guest_identity(self):
        self.suffix = "\n"
        self.assertEqual(self.exercise()["completed"], 1)

    def test_ack_before_input(self):
        self.ack = "stale"
        with self.assertRaisesRegex(RuntimeError, "acknowledgment"):
            self.exercise()
        self.assertEqual(self.active, {1: None})


if __name__ == "__main__":
    unittest.main()
