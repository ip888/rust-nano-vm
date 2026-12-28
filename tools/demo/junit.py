#!/usr/bin/env python3
"""Run the compiled catalogue JUnit example on a private, disposable KVM fleet."""
import argparse
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import time

from smoke import headroom, oom_count, require, run_private

EXAMPLE = Path(__file__).resolve().parents[2] / "clients/java-testcontainers/examples/junit"
CLASS = "app.nanovm.example.CatalogueKvmIT"


def check_report(path, previous):
    require(path.is_file() and path.stat().st_mtime_ns != previous, "missing or stale JUnit report")
    with path.open("rb") as source:
        data = source.read(65537)
    require(len(data) <= 65536, "oversized Surefire summary")
    lines = data.decode("utf-8").splitlines()
    require(f"Test set: {CLASS}" in lines, "unexpected JUnit suite")
    summaries = [line for line in lines if line.startswith("Tests run:")]
    require(len(summaries) == 1 and re.fullmatch(
        r"Tests run: [1-9][0-9]*, Failures: 0, Errors: 0, Skipped: 0, Time elapsed: .+ -- in "
        + re.escape(CLASS), summaries[0]), "missing, skipped or failed JUnit tests")


def wait_for_group(proc, timeout=240):
    """Only for a fresh private session started by this process."""
    deadline = time.monotonic() + timeout
    try:
        # Keep the leader unreaped until its descendants have been signalled.
        # WNOWAIT prevents a recycled PID from identifying an unrelated group.
        while os.waitid(os.P_PID, proc.pid, os.WEXITED | os.WNOHANG | os.WNOWAIT) is None:
            if time.monotonic() >= deadline:
                raise subprocess.TimeoutExpired(proc.args, timeout)
            time.sleep(0.05)
    finally:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        finally:
            proc.wait(timeout=5)
    return proc.returncode


def junit(api, addr, token):
    require(api("/health")["backend"] == "fleet", "requires the KVM fleet server")
    report = EXAMPLE / "target/surefire-reports" / (CLASS + ".txt")
    previous = report.stat().st_mtime_ns if report.exists() else None
    env = {k: os.environ[k] for k in ("HOME", "JAVA_HOME", "MAVEN_OPTS", "PATH")
           if k in os.environ}
    env.update(NANOVM_URL="http://" + addr, NANOVM_API_TOKEN=token)
    # Only run the trusted, precompiled example. No network dependency resolution.
    cmd = ["mvn", "-o", "-B", "-Dtest=" + CLASS, "-DargLine=-Xmx192m", "surefire:test"]
    proc = subprocess.Popen(cmd, cwd=EXAMPLE, env=env, start_new_session=True)
    code = wait_for_group(proc)
    require(code == 0, f"Maven exited with {code}")
    check_report(report, previous)
    # Check ownership before the private server's fallback cleanup runs.
    require(not api("/vms")["vms"], "driver left VMs behind")
    require(not api("/snapshots")["snapshots"], "driver left snapshots behind")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    for name in ("kernel", "archive", "server", "worker", "jailer"):
        parser.add_argument("--" + name, type=Path, required=True)
    args = parser.parse_args()
    args.app = "python"
    require(shutil.which("mvn"), "set PATH to the Maven executable")
    compiled = EXAMPLE / "target/test-classes" / (CLASS.replace(".", "/") + ".class")
    require(compiled.is_file(), "compile the JUnit example first")
    root = args.output.absolute()
    root.mkdir(mode=0o700)
    initial = oom_count()
    headroom(root, 384 + 512)  # reserve additional room for Maven and its test JVM
    run_private(args, 384, "initramfs", None, initial, external=junit)


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    main()
