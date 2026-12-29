"""Instrument a staged probe init or check a single pre-JVM restore trace."""

import argparse
from pathlib import Path
import re
import sys


# No synthetic fork IDs or acknowledgments. If the host never sends an ID,
# allow boot to continue so the trace check can diagnose the missed window.
EARLY = """echo NANOVM_PETCLINIC_COLD
for n in 1 2 3 4 5 6 7 8 9 10; do
    if [ -s /run/nanovm/fork_id ]; then
        break
    fi
    $BB sleep 1
done
# Also check the ID published during the last sleep.
if [ -s /run/nanovm/fork_id ]; then
    echo "[test] before JVM, host fork_id=$($BB cat /run/nanovm/fork_id)"
fi
"""


ID_MARKER = "[test] before JVM, host fork_id="
LAUNCH = "[init] launching JVM"


def instrument(src):
    marker = "# ---- JVM launch"
    if (src.count(marker) != 1 or EARLY in src
            or src.count(LAUNCH) != 1
            or not src.index(marker) < src.index(LAUNCH) < src.index("/opt/jdk-21/bin/java $JAVA_OPTS")
            or src.index("nanovm-agent alive after 1s") > src.index(marker)):
        raise ValueError("expected a single pre-JVM insertion point after agent startup")
    return src.replace(marker, EARLY + marker)


def verify(trace):
    ids = re.findall(r"\[test\] before JVM, host fork_id=(\S+)", trace)
    if trace.count(ID_MARKER) != 1 or len(ids) != 1 or not re.fullmatch("nanovm-fork-[a-f0-9]{32}", ids[0]):
        raise ValueError("missing or ambiguous host ID before JVM startup")
    callbacks = re.findall(
        r"NANOVM_ENTROPY_PROBE tag=fork=(\S+) provider=(\S+) hex=([0-9a-f]{64})(?=\s|$)",
        trace,
    )
    if (trace.count("NANOVM_ENTROPY_PROBE tag=fork=") != 2
            or [(i, p) for i, p, _ in callbacks] != [(ids[0], "default"), (ids[0], "sha1prng")]):
        raise ValueError("expected one matching callback for each provider")
    if not (trace.count(LAUNCH) == 1
            and trace.index(ID_MARKER) < trace.index(LAUNCH) < trace.index("NANOVM_ENTROPY_PROBE")
            and trace.index(LAUNCH) < trace.index("[warmup] health 200") < trace.index("NANOVM_PETCLINIC_READY")
            and trace.rindex("NANOVM_ENTROPY_PROBE tag=fork=") < trace.index("NANOVM_PETCLINIC_READY")):
        raise ValueError("unexpected startup or readiness order")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("operation", choices=["stage", "check"])
    parser.add_argument("path", type=Path)
    args = parser.parse_args()
    try:
        if args.operation == "stage":
            args.path.write_text(instrument(args.path.read_text()))
        else:
            verify(args.path.read_text(errors="replace"))
            print("PASS: host ID before JVM startup, matching callbacks, health 200 and readiness")
    except (OSError, ValueError) as err:
        sys.exit(f"early probe failed: {err}")
