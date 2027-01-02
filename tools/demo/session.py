"""One foreground local KVM session. No persistent manager or remote credentials."""
import argparse
import contextlib
import json
import os
from pathlib import Path
import platform
import signal
import subprocess
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from types import SimpleNamespace

if __name__ == "__main__":
    if sys.version_info < (3, 11):
        sys.exit("Install Python 3.11 or newer with lzma support.")
    sys.path.insert(0, str(Path(__file__).resolve().parent))

from admission import Admission, Busy, Host, worker_peak
from binary import check_no_ack, check_row, now, verify_app, wait
from local_setup import setup
from recovery import read, wait_file
from smoke import headroom, oom_count, require, run_private, sync_clock
from static_image import pack, pack_binary

ROOT = Path(__file__).resolve().parent.parent
BUSYBOX = ROOT / "guest/busybox"
STEPS = "prepare → snapshot → scale [--workers 1|2|4] → status → stop"


def parser():
    cli = argparse.ArgumentParser(prog="nanovm local", description=__doc__,
                                  epilog="First use: setup, then run. Session commands: " + STEPS)
    commands = cli.add_subparsers(dest="action", required=True)
    install = commands.add_parser("setup", help="fetch and verify the pinned Debian BusyBox guest tool")
    install.add_argument("--package", type=Path, help="use the exact pinned .deb offline")
    commands.add_parser("doctor", help="check the host and a single sample worker")
    for action in ("run", "session"):
        p = commands.add_parser(action, help="automatic sample or app" if action == "run"
                                else "enter commands on stdin", description=STEPS)
        app = p.add_mutually_exclusive_group()
        app.add_argument("--binary", type=Path, help="trusted static Linux amd64 HTTP server")
        app.add_argument("--manifest", type=Path, help="workload JSON with explicit inputs")
        p.add_argument("--port", type=int, help="HTTP port for --binary (default 8080)")
        p.add_argument("--sha256", help="expected lowercase SHA-256 of the application ELF")
        p.add_argument("--runtime-dir", type=Path, help="pinned glibc files for a dynamic manifest")
        p.add_argument("--oci-layout", type=Path, help="trusted local OCI layout for a manifest")
        p.add_argument("--oci-digest", help="expected sha256:... OCI manifest digest")
        p.add_argument("--budget-mib", type=int, help="enable aggregate memory admission (MiB)")
        if action == "run":
            p.add_argument("--check", action="store_true",
                           help="validate the input and requested capacity without starting a VM")
            p.add_argument("--workers", type=int, choices=(1, 2, 4), default=1)
    return cli


def emit(event, **fields):
    print(json.dumps(dict(event=event, **fields)), file=sys.__stdout__, flush=True)


def doctor(root, memory, workers):
    cpus = len(os.sched_getaffinity(0))
    require(workers in (1, 2, 4) and workers <= cpus,
            f"choose 1, 2 or 4 workers within the {cpus} available CPUs")
    # Reuse the advanced CLI's device, KVM API, disk and cgroup checks.
    result = subprocess.run([ROOT / "nanovm", "doctor", "--memory-mib", str(memory * workers),
                             "--snapshot-dir", root], stdout=sys.stderr, timeout=10)
    require(result.returncode == 0, "host check failed. See doctor output above")
    headroom(root, memory * workers)
    return cpus


def prepare(args, root):
    require((args.oci_layout is None) == (args.oci_digest is None),
            "supply both --oci-layout and --oci-digest")
    require(args.manifest or not (args.runtime_dir or args.oci_layout),
            "use --manifest for dynamic or OCI inputs")
    require(args.budget_mib is None or 1 <= args.budget_mib <= 65536,
            "choose --budget-mib between 1 and 65536")
    require(BUSYBOX.exists(), "run ./nanovm local setup first")
    if args.binary:
        return pack_binary(args.binary, args.port if args.port is not None else 8080,
                           ROOT / "guest/nanovm-agent", BUSYBOX, root / "image", sha256=args.sha256)
    manifest = args.manifest or ROOT / "sample/rust.json"
    oci = (args.oci_layout, args.oci_digest) if args.oci_layout else None
    cfg = pack(manifest, ROOT / "guest/nanovm-agent", BUSYBOX, root / "image",
               args.runtime_dir, oci, sha256=args.sha256)
    return cfg


def parse_step(line):
    parts = line.split()
    if parts in (["prepare"], ["snapshot"], ["status"], ["stop"], ["scale"]):
        return parts[0], 1
    if len(parts) == 3 and parts[:2] == ["scale", "--workers"] and parts[2] in ("1", "2", "4"):
        return "scale", int(parts[2])
    raise ValueError("expected " + STEPS)


def steps(args):
    if args.action == "run":
        yield from [("prepare", 1), ("snapshot", 1), ("scale", args.workers),
                    ("status", 1), ("stop", 1)]
    else:
        if sys.stdin.isatty():
            print(STEPS, file=sys.stderr)
        for line in sys.stdin:
            if line.strip():
                yield parse_step(line)


class DeadlineExceeded(RuntimeError):
    pass


@contextlib.contextmanager
def wall_limit(seconds):
    """A private CLI operation runs on the Linux supervisor's main thread."""
    def expired(*_):
        raise DeadlineExceeded("Guest response timed out. Check the app readiness contract")
    previous, _ = signal.getitimer(signal.ITIMER_REAL)
    if previous and previous <= seconds:
        yield
        return
    start = time.monotonic()
    handler = signal.signal(signal.SIGALRM, expired)
    try:
        signal.setitimer(signal.ITIMER_REAL, seconds)
        yield
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, handler)
        if previous:
            signal.setitimer(signal.ITIMER_REAL, max(0.000001, previous - (time.monotonic() - start)))


class Session:
    def __init__(self, api, cfg, sample, root, initial, gate=None, events=None, private=False):
        self.private = private
        self.events = events or emit
        self.gate = gate
        self.api, self.cfg, self.sample = api, cfg, sample
        self.root, self.initial = root, initial
        self.port = cfg.get("guest_port")
        self.snapshot = None
        self.ids, self.nonces = set(), set()
        self.lock = threading.Lock()

    def file(self, vm, path, hint, deadline, cancel):
        limit = min(15, deadline - time.monotonic()) if deadline is not None else 15
        try:
            return wait_file(self.api, vm, path, limit, cancel)
        except TimeoutError as exc:
            raise RuntimeError(hint) from exc

    def ready(self, api, vm, deadline=None, cancel=None):
        if self.port:
            with wall_limit(15) if self.private else contextlib.nullcontext():
                data = wait(lambda: api(f"/vms/{vm}/ports/{self.port}", raw_http=True), 15,
                            f"GET / on guest port {self.port} must return HTTP 200 within 15 seconds")
        else:
            path = "/tmp/" + self.cfg["ready_file"]
            data = self.file(vm, path, f"worker must publish {path} within 15 seconds", deadline, cancel)
        require(len(data) <= 4096, "readiness response exceeds 4096 bytes")
        try:
            text = data.decode()
        except UnicodeDecodeError as err:
            raise ValueError("readiness response must be UTF-8") from err
        verify_app(api, vm)
        return text

    def reserve(self, cancel):
        if self.gate is None:
            return contextlib.nullcontext()
        return self.gate.reserve("local", time.monotonic() + 45, cancel)

    def capture(self):
        require(self.snapshot is None, "snapshot already exists. Use scale")
        headroom(self.root, self.cfg["memory_mib"])
        require(oom_count() == self.initial, "host OOM")
        start = now()
        vm = self.api("/vms", "POST", {"template": "local", "memory_mib": self.cfg["memory_mib"],
                                        "port_forwards": [{"guest_port": self.port}] if self.port else []})["id"]
        try:
            self.api(f"/vms/{vm}/start", "POST")
            sync_clock(self.api, vm)
            row = self.ready(self.api, vm)
            if self.cfg["fork_ack"]:
                check_no_ack(self.api, vm)
            if self.sample:
                initial = json.loads(row)
                self.seed = initial["seed"]
                check_row(initial, 0, self.seed, self.nonces)
            before = now()
            self.snapshot = self.api(f"/vms/{vm}/snapshot", "POST")["id"]
            elapsed = now() - before
        finally:
            self.api(f"/vms/{vm}", "DELETE")
        self.events("snapshot", parent_ready_us=before-start, snapshot_us=elapsed)

    def worker(self, cancel, *, retain=None):
        deadline = time.monotonic() + 45

        def api(*args, **kwargs):
            remaining = deadline - time.monotonic()
            if cancel.is_set() or remaining <= 0:
                raise RuntimeError("worker cancelled or timed out")
            return self.api(*args, timeout=min(remaining, 25), **kwargs)

        headroom(self.root, self.cfg["memory_mib"])
        require(oom_count() == self.initial, "host OOM")
        start = now()
        vm = api(f"/snapshots/{self.snapshot}/fork", "POST")["vm"]["id"]
        kept = False
        try:
            forked = now()
            identity = read(api, vm, "/run/nanovm/fork_id").strip()
            with self.lock:
                require(identity and identity not in self.ids, "missing or repeated fork ID")
                self.ids.add(identity)
            sync_clock(api, vm)
            if self.cfg["fork_ack"]:
                ack = self.file(vm, "/tmp/fork-ack", "worker must write a fresh fork ID to /tmp/fork-ack",
                                deadline, cancel)
                require(ack.strip() == identity, "wrong fork acknowledgment")
            data = self.ready(api, vm, deadline, cancel)
            ready = now()
            if self.sample:
                api(f"/vms/{vm}/files", "POST", {"path": "/tmp/job1", "content": [1], "mode": 0o644})
                row = json.loads(self.file(vm, "/tmp/out1", "sample did not publish /tmp/out1. "
                                           "Verify the release checksums", deadline, cancel))
                with self.lock:
                    check_row(row, 1, self.seed, self.nonces)
                output = {"counter": row["count"], "fixture": row["fixture"]}
            else:
                output = {"http": 200} if self.port else {"acknowledged": True}
                output["ready"] = data
            result_us = now() - start
            if self.gate:
                self.gate.observe("local", worker_peak(vm))
            result = dict(fork_id=identity.decode(), fork_api_us=forked-start, ready_us=ready-start,
                          result_us=result_us, **output)
            if retain is not None:
                retain(vm, result)
                kept = True
            return result
        finally:
            if not kept:
                self.api(f"/vms/{vm}", "DELETE")

    def scale(self, workers):
        require(self.snapshot is not None, "run snapshot before scale")
        doctor(self.root, self.cfg["memory_mib"], workers)
        cancel = threading.Event()
        def launch():
            with self.reserve(cancel):
                return self.worker(cancel)

        if self.gate:
            capacity = self.gate.status("local", requested=workers)
            if capacity["available_slots"] < workers:
                raise Busy(dict(capacity, requested_workers=workers,
                                minimum_budget_mib=workers * capacity["next_mib"]))
        with ThreadPoolExecutor(max_workers=workers) as pool:
            try:
                jobs = [pool.submit(launch) for _ in range(workers)]
                results = [job.result() for job in jobs]
            except BaseException:
                cancel.set()
                raise
        require(not self.api("/vms")["vms"], "worker cleanup failed")
        emit("scale", workers=workers, results=results)

    def commands(self, stream):
        for action, workers in stream:
            if action == "stop":
                return
            if action == "status":
                emit("status", guests=len(self.api("/vms")["vms"]),
                     snapshots=len(self.api("/snapshots")["snapshots"]), forks=len(self.ids),
                     **({"capacity": self.gate.status("local")} if self.gate else {}))
            elif action == "snapshot":
                with self.reserve(threading.Event()):
                    self.capture()
            elif action == "scale":
                self.scale(workers)
            else:
                raise ValueError("already prepared. Use snapshot")


def admission_width(cpus):
    return max(width for width in (1, 2, 4) if width <= cpus)


def run(args, root):
    if args.action == "doctor":
        emit("doctor", cpus=doctor(root, 192, 1), busybox_installed=BUSYBOX.exists())
        return
    require(args.port is None or args.binary, "--port requires --binary")
    commands = steps(args)
    require(next(commands, (None,))[0] == "prepare", "start with prepare")
    initial = oom_count()
    cfg = prepare(args, root)
    memory = cfg["memory_mib"]
    cpus = doctor(root, memory, getattr(args, "workers", 1))
    gate = None
    check = getattr(args, "check", False)
    if args.budget_mib is not None or check:
        width = getattr(args, "workers", admission_width(cpus))
        budget = args.budget_mib if args.budget_mib is not None else width * (memory + 64)
        gate = Admission({"local": memory}, width, budget,
                         lambda: Host.read(root))
        require(gate.initial == initial, "host OOM during preparation")
        if args.action == "run":
            capacity = gate.status("local", requested=width)
            minimum = width * capacity["next_mib"]
            capacity.update(memory_mib=memory, requested_workers=width, minimum_budget_mib=minimum,
                            preflight=True)
            if capacity["available_slots"] < width:
                raise Busy(capacity)
            if check:
                emit("capacity", **capacity)
                return
    config = SimpleNamespace(app="local", output=root, fork_clock=True, kernel=ROOT / "guest/kernel",
                             archive=root / "image/guest.cpio.gz", server=ROOT / "nanovm-control-plane",
                             worker=ROOT / "nanovm-vmm-child", jailer=ROOT / "nanovm-jailer")

    def control(api, app, memory):
        emit("prepare", memory_mib=memory, cpus=cpus)
        Session(api, cfg, not (args.binary or args.manifest), root, initial, gate).commands(commands)

    try:
        run_private(config, memory, "initramfs", control, initial)
    except RuntimeError as err:
        if "server.log" in str(err) or "server startup failed" in str(err):
            raise RuntimeError("local server failed. Check release checksums, loopback access "
                               "and /var/tmp permissions") from err
        raise


def main():
    args = parser().parse_args()
    os.umask(0o077)
    require(platform.system() == "Linux" and platform.machine() == "x86_64" and os.geteuid() != 0,
            "use an unprivileged Linux x86-64 account")
    if args.action == "setup":
        setup(BUSYBOX, args.package)
        emit("setup", verified=True)
        return
    # Keep private worker sockets below the Unix path limit. No paths supplied by guests.
    with tempfile.TemporaryDirectory(dir="/var/tmp", prefix="nanovm-") as work:
        with open(os.devnull, "w") as log, contextlib.redirect_stdout(log):
            run(args, Path(work))
    if args.action != "doctor":
        emit("stop", cleaned=True)


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    signal.signal(signal.SIGHUP, signal.default_int_handler)
    if sys.argv[1:2] == ["--app"]:
        signal.signal(signal.SIGINT, signal.default_int_handler)
        from simple import main as simple_main
        sys.exit(simple_main(sys.argv[2:]))
    try:
        main()
    except Busy as exc:
        emit("capacity", **exc.status)
        sys.exit(75)
    except KeyboardInterrupt:
        emit("cancelled", message="Session interrupted")
        sys.exit(130)
    except Exception as exc:
        emit("error", message=str(exc))
        sys.exit(f"Local session failed: {exc}")
