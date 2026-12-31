"""Exercise the single-operator preset with a local, scripted session."""
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
from xml.etree import ElementTree as ET

from console import batch_run, junit
from preset import CapacityError, JOBS, Trial
from test_lifecycle import child


SESSION = """
import json, sys
n = 0
for command in sys.stdin:
    step = command.strip()
    if step == "prepare":
        record = dict(memory_mib=192)
    elif step == "snapshot":
        record = dict(snapshot_us=2, parent_ready_us=1)
    elif step == "scale":
        n += 1
        record = dict(results=[dict(fork_id=str(n), counter=1, fixture="WarmSeed",
                                    fork_api_us=1234, ready_us=3000, result_us=4500)])
    elif step == "status":
        record = dict(guests=0, snapshots=1, forks=n)
    print(json.dumps(dict(record, event=step)))
print(json.dumps(dict(event="stop", cleaned=True)))
"""


class Batch(unittest.TestCase):
    def run_suite(self, session=SESSION, checks=None, cancel=False):
        with tempfile.TemporaryDirectory() as tmp:
            pending = Path(tmp) / "pending"
            trial = Trial(None)
            if cancel:
                trial.cancel.set()
            with (patch("preset.stage"), patch("preset.marker", return_value=pending),
                  patch("preset.capacity", side_effect=checks), patch("console.signal.signal"),
                  patch("preset.launch", side_effect=lambda *_: child(session)) as launch,
                  patch("sys.stdout", new_callable=io.StringIO) as output):
                code = batch_run(trial, "json")
                result = json.loads(output.getvalue())
                self.assertEqual(launch.call_count, 0 if cancel else 1)
                self.assertEqual(pending.exists(), not result["cleaned"])
                return code, result

    def test_repeatable_ids_and_junit(self):
        for _ in range(2):
            code, report = self.run_suite()
            self.assertEqual(code, 0)
            self.assertTrue(report["cleaned"])
            self.assertEqual(tuple(w["job"] for w in report["workers"]), JOBS)
            xml = ET.fromstring(junit(report))
            self.assertEqual(xml.get("failures"), "0")
            self.assertEqual([c.get("name") for c in xml], [*JOBS, "lifecycle"])
            self.assertEqual(xml[0].get("time"), "0.004500")

    def test_capacity_stops_before_next_fork(self):
        code, report = self.run_suite(checks=[None, None, CapacityError()])
        self.assertEqual((code, report["phase"], report["cleaned"]), (1, "capacity", True))
        xml = ET.fromstring(junit(report))
        self.assertEqual(len(xml.findall("./testcase/skipped")), 2)
        self.assertEqual(xml.find("./testcase/failure").get("message"), "capacity")

    def test_cancel_is_not_a_passing_build(self):
        code, report = self.run_suite(cancel=True)
        self.assertEqual((code, report["phase"]), (1, "cancelled"))

    def test_reject_duplicate_worker_or_wrong_type(self):
        for session in (SESSION.replace("str(n)", "'same'"), SESSION.replace("counter=1", "counter=True")):
            code, report = self.run_suite(session)
            self.assertEqual((code, report["phase"], report["cleaned"]), (1, "failed", True))

    def test_strict_inventory_and_stop_types(self):
        for session, phase in ((SESSION.replace("guests=0", "guests=False"), "failed"),
                               (SESSION.replace("cleaned=True", "cleaned=1"), "blocked")):
            code, report = self.run_suite(session)
            self.assertEqual((code, report["phase"]), (1, phase))

    def test_unconfirmed_stop_fails_even_after_three_results(self):
        code, report = self.run_suite(SESSION.replace("cleaned=True", "cleaned=False"))
        self.assertEqual(len(report["workers"]), 3)
        self.assertEqual((code, report["phase"], report["cleaned"]), (1, "blocked", False))
        self.assertEqual(ET.fromstring(junit(report)).get("failures"), "1")
