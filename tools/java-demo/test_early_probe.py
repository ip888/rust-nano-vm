from pathlib import Path
import subprocess
import tempfile
import unittest

from early_probe import EARLY, instrument, verify

FORK = "nanovm-fork-" + "1" * 32
TRACE = f"""[test] before JVM, host fork_id={FORK}
[init] launching JVM via PropertiesLauncher
NANOVM_ENTROPY_PROBE tag=fork={FORK} provider=default hex={'a' * 64}
NANOVM_ENTROPY_PROBE tag=fork={FORK} provider=sha1prng hex={'b' * 64}
[warmup] health 200 after 0s
NANOVM_PETCLINIC_READY
"""


class EarlyProbeTest(unittest.TestCase):
    def test_only_instruments_once_between_agent_and_jvm(self):
        src = (Path(__file__).resolve().parents[1] / "java-rootfs/init.sh").read_text()
        staged = instrument(src)
        self.assertLess(staged.index("nanovm-agent alive"), staged.index("echo NANOVM_PETCLINIC_COLD"))
        self.assertLess(staged.index("before JVM"), staged.index("/opt/jdk-21/bin/java $JAVA_OPTS"))
        for changed in [staged, src.replace("# ---- JVM launch", "")]:
            with self.assertRaises(ValueError):
                instrument(changed)

    def test_poll_includes_final_sleep_and_stays_bounded(self):
        # Execute the actual shell fragment with a deterministic stand-in for sleep.
        setup = r"""
set -eu
count=0
BB=fake_busybox
fake_busybox() {
    case "$1" in
        sleep)
            [ "$2" = 1 ]
            count=$((count + 1))
            if [ "$count" = "$arrival" ]; then echo "$id" > fork_id; fi
            ;;
        cat) cat "$2" ;;
        *) exit 1 ;;
    esac
}
if [ "$arrival" = 0 ]; then echo "$id" > fork_id; fi
"""
        script = setup + EARLY.replace("/run/nanovm/fork_id", "fork_id") + 'echo "waited=$count"'
        for arrival in (0, 1, 10, 11):
            with self.subTest(arrival=arrival), tempfile.TemporaryDirectory() as tmp:
                result = subprocess.run(
                    ["sh", "-c", script], cwd=tmp, check=True, timeout=5,
                    env={"arrival": str(arrival), "id": FORK, "PATH": "/usr/bin:/bin"},
                    text=True, capture_output=True,
                )
                expected = ["NANOVM_PETCLINIC_COLD"]
                if arrival <= 10:
                    expected.append(f"[test] before JVM, host fork_id={FORK}")
                expected.append(f"waited={min(arrival, 10)}")
                self.assertEqual(result.stdout.splitlines(), expected)

    def test_valid_child(self):
        verify(TRACE)

    def test_rejects_missing_duplicate_and_mismatched_records(self):
        for line in TRACE.splitlines():
            with self.subTest(line=line), self.assertRaises(ValueError):
                verify(TRACE.replace(line, ""))
        for bad in [TRACE.replace(FORK, "nanovm-fork-" + "2" * 32, 1),
                    TRACE + TRACE.splitlines()[1], TRACE.replace("b" * 64, "b" * 12)]:
            with self.assertRaises(ValueError):
                verify(bad)

    def test_rejects_late_id_and_premature_readiness(self):
        lines = TRACE.splitlines()
        for order in [
            (1, 0, 2, 3, 4, 5),  # ID after launch but before both callbacks
            (0, 2, 1, 3, 4, 5),  # first callback before launch
            (0, 1, 2, 3, 5, 4),  # ready before health
            (0, 1, 2, 4, 5, 3),  # ready before second callback
            (0, 1, 1, 2, 3, 4, 5),  # ambiguous launch
        ]:
            with self.assertRaises(ValueError):
                verify("\n".join(lines[i] for i in order))
