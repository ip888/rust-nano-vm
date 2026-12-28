#!/usr/bin/env python3
"""Run the compiled catalogue JUnit example on a private, disposable KVM fleet."""
import argparse
import os
from pathlib import Path
import shutil
import signal
import subprocess
import xml.etree.ElementTree as ET

from smoke import headroom, oom_count, require, run_private

EXAMPLE = Path(__file__).resolve().parents[2] / "clients/java-testcontainers/examples/junit"
CLASS = "app.nanovm.example.CatalogueKvmIT"


def check_report(path, previous):
    require(path.is_file() and path.stat().st_mtime_ns != previous, "missing or stale JUnit report")
    suite = ET.parse(path).getroot()
    require(suite.get("name") == CLASS and int(suite.get("tests", 0)) > 0,
            "expected catalogue tests")
    for field in ("failures", "errors", "skipped"):
        require(suite.get(field) == "0", "JUnit reported " + field)


def junit(api, addr, token):
    require(api("/health")["backend"] == "fleet", "requires the KVM fleet server")
    report = EXAMPLE / "target/surefire-reports" / ("TEST-" + CLASS + ".xml")
    previous = report.stat().st_mtime_ns if report.exists() else None
    env = {k: os.environ[k] for k in ("HOME", "JAVA_HOME", "MAVEN_OPTS", "PATH")
           if k in os.environ}
    env.update(NANOVM_URL="http://" + addr, NANOVM_API_TOKEN=token)
    # Only run the trusted, precompiled example. No network dependency resolution.
    cmd = ["mvn", "-o", "-B", "-Dtest=" + CLASS, "-DargLine=-Xmx192m", "surefire:test"]
    proc = subprocess.Popen(cmd, cwd=EXAMPLE, env=env, start_new_session=True)
    try:
        code = proc.wait(timeout=240)
    finally:
        if proc.poll() is None:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            proc.wait(timeout=5)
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
