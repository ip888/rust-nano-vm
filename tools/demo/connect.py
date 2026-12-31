"""Run the bundled sample on an explicitly selected, trusted Linux KVM host."""
import argparse
import json
import os
from pathlib import Path
import platform
import re
import signal
import subprocess
import sys
import threading


def require(condition, message):
    if not condition:
        raise ValueError(message)


def command(host, bundle, doctor):
    # Restricted POSIX path grammar shared by the two transports. OpenSSH
    # sends one shell command string, even when invoked with an argv list.
    require(re.fullmatch(r"(?:/[A-Za-z0-9_][A-Za-z0-9_.-]*)+", bundle),
            "use an absolute Linux bundle directory without spaces or traversal")
    action = "doctor" if doctor else "session"
    engine = ["/usr/bin/timeout", "-k", "15s", "120s", "./nanovm", "local", action]
    if host is None:
        require(platform.system() == "Linux" and platform.machine() == "x86_64",
                "local execution needs Linux x86-64. Choose an approved SSH host instead")
        return engine, bundle
    require(re.fullmatch(r"[a-z_][a-z0-9_-]{0,31}@[A-Za-z0-9][A-Za-z0-9.-]{0,252}", host)
            and not host.startswith("root@"), "use an unprivileged user@hostname")
    ssh = Path(os.environ["SystemRoot"]) / "System32/OpenSSH/ssh.exe" if os.name == "nt" else Path("/usr/bin/ssh")
    require(ssh.is_absolute(), "use system OpenSSH")
    return [str(ssh), "-F", "none", "-T", "-a", "-x",
            "-oBatchMode=yes", "-oStrictHostKeyChecking=yes", "-oUpdateHostKeys=no",
            "-oClearAllForwardings=yes", "-oConnectTimeout=10",
            "-oServerAliveInterval=10", "-oServerAliveCountMax=2", host,
            f"cd '{bundle}' && exec " + " ".join(engine)], None


def exchange(argv, cwd, request):
    # Bound host output and wait time. GNU timeout independently supervises
    # the Linux session if the client or its transport disappears.
    with subprocess.Popen(argv, cwd=cwd, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        timer = threading.Timer(160, proc.kill)
        timer.start()
        try:
            proc.stdin.write(request)
            proc.stdin.close()
            data = proc.stdout.read(65537)
            require(len(data) <= 65536, "unexpectedly large session response")
            require(proc.wait() == 0, "session failed. Check host access, doctor and cleanup")
        finally:
            timer.cancel()
            timer.join()
            if proc.poll() is None:
                proc.terminate()
                try:
                    # Give GNU timeout its full 15 s escalation period.
                    proc.wait(20)
                except subprocess.TimeoutExpired:
                    proc.kill()
    return [json.loads(line) for line in data.splitlines()]


def integer(row, name, minimum=0):
    value = row.get(name)
    require(type(value) is int and minimum <= value < 2**63, f"invalid {name}")
    return value


def validate(rows, workers):
    require(all(isinstance(row, dict) and "backend" not in row for row in rows),
            "expected Linux local session output")
    events = [row.get("event") for row in rows]
    if workers is None:
        require(events == ["doctor"] and rows[0].get("busybox_installed") is True,
                "check the Linux host and complete ./nanovm local setup there")
        integer(rows[0], "cpus", 1)
        return
    require(events == ["prepare", "snapshot", "scale", "status", "stop"], "incomplete session")
    require(type(workers) is int and workers in (1, 2, 4)
            and integer(rows[0], "cpus", 1) >= workers
            and integer(rows[0], "memory_mib") == 192, "unexpected sample configuration")
    integer(rows[1], "parent_ready_us")
    integer(rows[1], "snapshot_us")
    scale, status, stop = rows[2:]
    jobs = scale.get("results")
    require(isinstance(jobs, list) and len(jobs) == integer(scale, "workers") == workers,
            "unexpected batch size")
    ids = set()
    for job in jobs:
        require(isinstance(job, dict) and integer(job, "counter") == 1 and job.get("fixture") == "WarmSeed",
                "wrong sample result")
        ident = job.get("fork_id")
        require(isinstance(ident, str) and ident and ident not in ids, "missing or repeated fork ID")
        require(re.fullmatch(r"[A-Za-z0-9_-]{1,128}", ident), "invalid fork ID")
        require(integer(job, "fork_api_us") <= integer(job, "ready_us") <= integer(job, "result_us"),
                "inconsistent worker milestones")
        ids.add(ident)
    for field in ("guests", "snapshots", "forks"):
        integer(status, field)
    require(status == dict(event="status", guests=0, snapshots=1, forks=workers)
            and stop.get("cleaned") is True, "verify Linux host cleanup")


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    destination = parser.add_mutually_exclusive_group(required=True)
    destination.add_argument("--local", action="store_true", help="this Linux x86-64 host")
    destination.add_argument("--ssh", metavar="USER@HOST", help="authorized Linux host with a known key")
    parser.add_argument("--bundle", required=True, help="absolute verified bundle directory on Linux")
    parser.add_argument("action", choices=("doctor", "run"))
    presets = {"rust-smoke": 1, "rust-pair": 2}
    scale = parser.add_mutually_exclusive_group()
    scale.add_argument("--workers", type=int, choices=(1, 2, 4))
    scale.add_argument("--preset", choices=presets, help="one or two WarmSeed workers")
    args = parser.parse_args()
    doctor = args.action == "doctor"
    if doctor and (args.workers or args.preset):
        parser.error("--workers and --preset apply only to run")
    workers = None if doctor else args.workers or presets.get(args.preset, 1)
    request = b"" if doctor else f"prepare\nsnapshot\nscale --workers {workers}\nstatus\nstop\n".encode()
    argv, cwd = command(args.ssh, args.bundle, doctor)
    rows = exchange(argv, cwd, request)
    validate(rows, workers)
    print(json.dumps({"execution": "remote" if args.ssh else "local", "events": rows}))


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    if hasattr(signal, "SIGHUP"):
        signal.signal(signal.SIGHUP, signal.default_int_handler)
    try:
        main()
    except KeyboardInterrupt:
        sys.exit("Client interrupted. Verify cleanup on the Linux engine.")
    except (ValueError, OSError, KeyError) as error:
        sys.exit(f"Connection failed. {error}")
