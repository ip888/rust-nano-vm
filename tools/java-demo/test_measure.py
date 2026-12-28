"""Recorder tests use synthetic host counters and no KVM resources."""
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

import measure


HEALTHY = dict(MemAvailable=2800 * 1024, SwapFree=5000 * 1024,
               disk_mib=3000, memory_full_avg10=0.0, oom_kill=1)


class TrialTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def test_preflight_refuses_before_launch(self):
        for change in (dict(disk_mib=2687), dict(MemAvailable=1279 * 1024),
                       dict(SwapFree=0), dict(memory_full_avg10=5)):
            with self.subTest(change), tempfile.TemporaryDirectory() as out:
                with patch("measure.sample", return_value=HEALTHY | change):
                    result = measure.run(Path(out), self.root, ["must-not-execute"])
                self.assertIn("refused", result)
                self.assertNotIn("exit", result)

    def test_runtime_guard_and_preflight_are_distinct(self):
        self.assertIsNone(measure.guard(HEALTHY | dict(disk_mib=700), False))
        for change in (dict(disk_mib=639), dict(MemAvailable=159 * 1024),
                       dict(MemAvailable=500 * 1024, SwapFree=0),
                       dict(memory_full_avg10=50)):
            with self.subTest(change):
                self.assertIsNotNone(measure.guard(HEALTHY | change, False))

    def test_new_oom_stops_only_the_owned_child(self):
        with patch("measure.sample", side_effect=[HEALTHY.copy(),
                   HEALTHY | dict(oom_kill=2), HEALTHY | dict(oom_kill=2)]):
            result = measure.run(self.root, self.root,
                                 [sys.executable, "-c", "import time; time.sleep(10)"])
        self.assertEqual(result["abort"], "host OOM event")
        self.assertNotEqual(result["exit"], 0)

    def test_demo_has_its_own_terminal_session(self):
        script = "import os, sys; sys.exit(os.getsid(0) != os.getpid())"
        with patch("measure.sample", side_effect=lambda _: HEALTHY.copy()):
            result = measure.run(self.root, self.root, [sys.executable, "-c", script])
        self.assertEqual(result["exit"], 0)
        self.assertIsNone(result["abort"])

    def test_final_oom_invalidates_a_zero_exit(self):
        with patch("measure.sample", side_effect=[HEALTHY.copy(),
                   HEALTHY | dict(oom_kill=2)]):
            result = measure.run(self.root, self.root, [sys.executable, "-c", "pass"])
        self.assertEqual(result["exit"], 0)
        self.assertEqual(result["abort"], "host OOM event")

    def test_final_sample_keeps_the_original_stop_reason(self):
        with patch("measure.sample", side_effect=[HEALTHY.copy(),
                   HEALTHY | dict(disk_mib=200), HEALTHY | dict(oom_kill=2)]):
            result = measure.run(self.root, self.root,
                                 [sys.executable, "-c", "import time; time.sleep(10)"])
        self.assertEqual(result["abort"], "host under pressure")

    def test_failed_demo_is_preserved_with_separate_streams(self):
        script = ("import sys; sys.stdout.buffer.write(b'ready\\xff\\n'); "
                  "print('failure', file=sys.stderr); sys.exit(7)")
        with patch("measure.sample", side_effect=lambda _: HEALTHY.copy()):
            result = measure.run(self.root, self.root, [sys.executable, "-c", script])
        self.assertEqual(result["exit"], 7)
        self.assertIsNone(result["abort"])
        self.assertRegex((self.root / "demo.log").read_text(), r"^\d+\.\d+ ready\ufffd\n$")
        self.assertEqual((self.root / "worker.log").read_text(), "failure\n")
        rows = (self.root / "host.jsonl").read_text().splitlines()
        self.assertGreaterEqual(json.loads(rows[-1])["elapsed"], result["elapsed"])

    def test_leftovers_fail_a_successful_command_and_are_retained(self):
        demo = self.root / "demo"
        demo.write_text(
            "#!/bin/sh\n"
            "while [ \"$1\" != --snapshot-root ]; do shift || exit 1; done\n"
            "mkdir \"$2\" && touch \"$2/unexpected\"\n"
        )
        demo.chmod(0o700)
        out = self.root / "trial"
        args = ["measure", str(out), "--snapshot-parent", str(self.root)]
        for flag in ("demo", "worker", "kernel", "initramfs", "jailer"):
            args.extend(["--" + flag, str(demo)])
        with patch.object(sys, "argv", args), patch("measure.signal.signal"), \
                patch("measure.sample", side_effect=lambda _: HEALTHY.copy()), \
                patch("sys.stdout"):
            self.assertEqual(measure.main(), 2)
            with self.assertRaises(FileExistsError):
                measure.main()
        trial = json.loads((out / "trial.json").read_text())
        self.assertEqual(trial["exit"], 0)
        self.assertFalse(trial["clean"])
        self.assertEqual(trial["argv"][-3:], ["--verify-state", "--forks", "3"])
        self.assertTrue(list(self.root.glob("nanovm-measure-*/snapshots/unexpected")))
