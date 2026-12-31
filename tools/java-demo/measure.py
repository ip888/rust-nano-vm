#!/usr/bin/env python3
"""Run one bounded, sequential three-copy Petclinic trial on a Linux KVM host."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time

MIB = 1024**2


def fields(path, names):
    values = {}
    for line in Path(path).read_text().splitlines():
        key, value, *_ = line.split()
        key = key.rstrip(":")
        if key in names:
            values[key] = int(value)
    return values


def sample(root):
    result = fields("/proc/meminfo", {"MemAvailable", "SwapFree", "Dirty", "Writeback"})
    result.update(fields("/proc/vmstat", {"pswpin", "pswpout", "pgmajfault",
                                         "pgpgin", "pgpgout", "oom_kill"}))
    result["disk_mib"] = shutil.disk_usage(root).free // MIB
    for resource in ("memory", "io"):
        for line in Path("/proc/pressure", resource).read_text().splitlines():
            kind, *parts = line.split()
            stats = dict(pair.split("=") for pair in parts)
            result[f"{resource}_{kind}_us"] = int(stats["total"])
            result[f"{resource}_{kind}_avg10"] = float(stats["avg10"])
    return result


def guard(row, initial):
    available = row["MemAvailable"] / 1024
    swap = row["SwapFree"] / 1024
    if initial:
        # Reserve the full 2 GiB image plus space for the host.
        if row["disk_mib"] < 2688:
            return "insufficient snapshot space"
        if available < 1280 or (available < 5120 and swap < 4096):
            return "insufficient memory headroom"
        if row["memory_full_avg10"] >= 5:
            return "memory pressure before launch"
    elif (row["disk_mib"] < 640 or available < 160
          or (available < 512 and swap < 2048)
          or row["memory_full_avg10"] >= 50):
        return "host under pressure"


def run(out, root, argv, stop=None):
    start = None
    abort = None
    with (out / "host.jsonl").open("x") as metrics, (out / "demo.log").open("x") as log, \
            (out / "worker.log").open("xb") as err:
        def record():
            row = sample(root)
            row["elapsed"] = time.monotonic() - start if start is not None else 0
            print(json.dumps(row), file=metrics, flush=True)
            return row

        first = record()
        refused = guard(first, True)
        if refused:
            return {"refused": refused}
        if stop and stop.is_set():
            return {"refused": "cancelled"}
        start = time.monotonic()
        env = dict(os.environ, NANOVM_TIMING="1", NANOVM_SERIAL_STDERR="1")

        def stop_reason(row):
            if row.get("oom_kill", 0) > first.get("oom_kill", 0):
                return "host OOM event"
            if row["elapsed"] > 600:
                return "trial budget exhausted"
            if stop and stop.is_set():
                return "cancelled"
            return guard(row, False)

        # Terminal Ctrl+C must reach only the recorder. The demo coordinates
        # worker shutdown after the recorder requests cancellation via SIGTERM.
        with subprocess.Popen(argv, stdout=subprocess.PIPE, stderr=err, env=env,
                              start_new_session=True) as proc:
            # Keep guest serial messages out of the demo's result lines.
            errors = []

            def capture():
                try:
                    for raw in proc.stdout:
                        line = raw.decode("utf-8", "replace").rstrip()
                        print(f"{time.monotonic() - start:.6f} {line}",
                              file=log, flush=True)
                except OSError as error:
                    errors.append(error)

            reader = threading.Thread(target=capture)
            reader.start()
            try:
                while proc.poll() is None:
                    if stop and stop.is_set():
                        abort = "cancelled"
                        break
                    if errors:
                        break
                    try:
                        proc.wait(timeout=1)
                    except subprocess.TimeoutExpired:
                        abort = stop_reason(record())
                        if abort:
                            break
            finally:
                # SIGTERM requests normal cancellation and fleet teardown.
                if proc.poll() is None:
                    proc.terminate()
                rc = proc.wait()
                elapsed = time.monotonic() - start
                reader.join()
            if errors:
                raise errors[0]
            # Include events between the last poll and exit, even for exit 0.
            final = record()
            abort = abort or stop_reason(final)
    return {"exit": rc, "elapsed": elapsed, "abort": abort}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--snapshot-parent", type=Path, default=Path("/var/tmp"))
    parser.add_argument("--worker", default="target/release/nanovm-vmm-child")
    parser.add_argument("--api-server", help="exercise this control plane instead of the direct demo")
    parser.add_argument("--demo", default="target/release/nanovm-java-demo")
    parser.add_argument("--jailer", default="target/release/nanovm-jailer")
    parser.add_argument("--kernel", default="tools/kernel/cache/bzImage-jvm")
    parser.add_argument("--initramfs", default="tools/java-rootfs/cache/initramfs.cpio.gz")
    parser.add_argument("--pace-forks", action="store_true",
                        help="API only. Log pressure waits separately from snapshot and fork requests")
    args = parser.parse_args()
    if args.pace_forks and not args.api_server:
        parser.error("--pace-forks requires --api-server")
    out = args.output
    out.mkdir(mode=0o700)
    files = [str(Path(p).resolve(strict=True)) for p in
             (args.api_server or args.demo, args.jailer, args.worker, args.kernel, args.initramfs)]
    hashes = {}
    for path in files:
        with open(path, "rb") as stream:
            hashes[path] = hashlib.file_digest(stream, "sha256").hexdigest()
    stop = threading.Event()
    for sig in (signal.SIGTERM, signal.SIGINT):
        signal.signal(sig, lambda *_: stop.set())
    root = Path(tempfile.mkdtemp(prefix="nanovm-measure-", dir=args.snapshot_parent.resolve()))
    demo, jailer, worker, kernel, initramfs = files
    cmd = [demo, "--kernel", kernel, "--initramfs", initramfs, "--jailer", jailer,
           "--vmm-child", worker, "--socket-dir", str(root / "sockets"),
           "--snapshot-root", str(root / "snapshots"), "--verify-state", "--forks", "3"]
    if args.api_server:
        client = Path(__file__).resolve().parents[1] / "demo" / "petclinic.py"
        cmd = [sys.executable, "-B", "-u", str(client), str(root / "api"),
               "--server", demo, "--kernel", kernel, "--archive", initramfs,
               "--jailer", jailer, "--worker", worker]
        if args.pace_forks:
            cmd.append("--pace-forks")
    info = {"argv": cmd, "sha256": hashes, "start_unix": time.time(),
            "page_bytes": os.sysconf("SC_PAGE_SIZE")}
    path = out / "trial.json"
    try:
        path.write_text(json.dumps(info, indent=2))
        info.update(run(out, root, cmd, stop))
    finally:
        # Never remove leftover snapshots or hide a teardown failure.
        if args.api_server and (root / "api").is_dir():
            for name in ("server.log", "templates.json"):
                artifact = root / "api" / name
                if artifact.is_file():
                    shutil.move(artifact, out / name)
        for directory in (root / "sockets", root / "snapshots", root / "api" / "ipc",
                          root / "api" / "snapshots", root / "api", root):
            if directory.exists() and not any(directory.iterdir()):
                directory.rmdir()
        info["clean"] = not root.exists()
        path.write_text(json.dumps(info, indent=2))
    print(json.dumps(info))
    if info.get("refused") or info.get("abort") or not info["clean"]:
        return 2
    return info["exit"]


if __name__ == "__main__":
    raise SystemExit(main())
