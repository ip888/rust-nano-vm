from pathlib import Path
import unittest

from early_probe import instrument, verify

FORK = "nanovm-fork-" + "1" * 32
TRACE = f"""[test] before JVM, host fork_id={FORK}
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
        for order in [(1, 0, 2, 3, 4), (0, 1, 2, 4, 3), (0, 1, 3, 4, 2)]:
            with self.assertRaises(ValueError):
                verify("\n".join(lines[i] for i in order))
