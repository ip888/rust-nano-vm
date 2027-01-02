"""Beginner interface for the verified Linux package. All inputs are local."""
import argparse
import contextlib
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import signal
import sys
import tempfile
import threading
from types import SimpleNamespace
from urllib.error import HTTPError

from admission import Admission, Busy, Host
import session
from smoke import oom_count, require, run_private
from static_image import BUSYBOX, MIB, file_bytes

ROOT = session.ROOT
EXAMPLES = """From a verified Linux x86-64 package:
  ./nanovm app setup --download
  ./nanovm app run sample
  ./nanovm app scale sample --instances 2
  ./nanovm app status
  ./nanovm app stop sample
  ./nanovm app run web --manifest web.json --sha256 ELF_SHA256 --allow-loopback --once
Only trusted snapshot-safe guests. No public ports. Use --json for scripts."""


class Usage(argparse.ArgumentParser):
    def error(self, message):
        raise ValueError(f"{message}. See ./nanovm app --help")


def parser():
    cli = Usage(prog="nanovm app", description="Run a trusted app locally on Linux KVM.",
                epilog=EXAMPLES, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = cli.add_subparsers(dest="action", required=True)
    install = commands.add_parser("setup", help="verify this package and host", allow_abbrev=False)
    source = install.add_mutually_exclusive_group()
    source.add_argument("--download", action="store_true", help="allow one verified Debian download")
    source.add_argument("--package", type=Path, help="use the pinned local BusyBox .deb offline")
    run = commands.add_parser("run", help="start the sample or an explicitly trusted app", allow_abbrev=False)
    run.add_argument("name", help="sample, or a local app name with --binary or --manifest")
    app = run.add_mutually_exclusive_group()
    app.add_argument("--binary", type=Path, help="trusted static Linux amd64 HTTP executable (ELF only). For JARs see LOCAL.md")
    app.add_argument("--manifest", type=Path, help="local app JSON. See LOCAL.md for the format")
    run.add_argument("--sha256", help="required digest of your executable")
    run.add_argument("--port", type=int, help="guest HTTP port with --binary (default 8080)")
    run.add_argument("--runtime-dir", type=Path, help="verified local glibc runtime")
    run.add_argument("--oci-layout", type=Path, help="local OCI layout for a manifest")
    run.add_argument("--oci-digest", help="pinned sha256:... OCI manifest digest")
    run.add_argument("--warm-seed", action="store_true", help="check the exact bundled worker protocol for a trusted file manifest")
    run.add_argument("--allow-loopback", action="store_true", help="allow a temporary loopback TCP proxy for a trusted HTTP guest")
    run.add_argument("--once", action="store_true", help="verify one result and stop")
    run.add_argument("--budget-mib", type=int, help="memory budget including worker overhead")
    status = commands.add_parser("status", help="check live apps in this package", allow_abbrev=False)
    status.add_argument("name", nargs="?")
    stop = commands.add_parser("stop", help="stop one local app and remove its saved state", allow_abbrev=False)
    stop.add_argument("name")
    scale = commands.add_parser("scale", help="resize a running app using its saved warm state", allow_abbrev=False)
    scale.add_argument("name")
    scale.add_argument("--instances", type=int, required=True, help="total desired guests (1, 2 or 4)")
    for cmd in (install, run, status, stop, scale):
        cmd.add_argument("--timeout", type=int, default=90, help="command deadline in seconds (1 to 300)")
        cmd.add_argument("--json", action="store_true", help="one JSON result on stdout")
        cmd.add_argument("--non-interactive", action="store_true", help="never prompt (default)")
    return cli


def verify():
    required = {"nanovm", "nanovm-control-plane", "nanovm-vmm-child", "nanovm-jailer",
                "guest/kernel", "guest/nanovm-agent", "sample/worker", "sample/rust.json",
                "sample/fixture.txt", "local/session.py", "local/simple.py", "local/managed.py"}
    required.update("local/" + item for item in (
        "admission.py", "binary.py", "dynamic_elf.py", "guest-clock.sh", "guest-init.sh",
        "local_oci.py", "local_setup.py", "recovery.py", "smoke.py", "static_image.py"))
    seen = set()
    for row in file_bytes(ROOT/"SHA256SUMS", MIB).decode().splitlines():
        sha, sep, name = row.partition("  ")
        require(sep and re.fullmatch("[0-9a-f]{64}", sha) and name not in seen
                and re.fullmatch(r"[a-zA-Z0-9._/-]+", name) and not Path(name).is_absolute()
                and ".." not in Path(name).parts, "Invalid SHA256SUMS. Extract a verified package")
        seen.add(name)
        data = file_bytes(ROOT/name, 128*MIB)
        require(hashlib.sha256(data).hexdigest() == sha, f"Checksum mismatch for {name}. Extract again")
    require(required <= seen, "Incomplete runtime. Extract the entire verified package")


def validate(args):
    require(re.fullmatch("[a-z][a-z0-9-]{0,31}", args.name),
            "Choose a short name starting with a lowercase letter. Use letters, digits and hyphens")
    if args.action == "scale":
        require(args.instances in (1, 2) or 4 <= args.instances <= 65536,
                "Choose 1, 2 or 4 instances. Use stop to remove all guests")
    if args.action != "run":
        return
    if args.name == "sample":
        require(not (args.binary or args.manifest or args.sha256), "Use another name for your own app")
    else:
        require(args.binary or args.manifest, "Use sample or supply --binary or --manifest and --sha256")
        require(re.fullmatch("[a-f0-9]{64}", args.sha256 or ""), "Supply the trusted executable SHA-256")
    require(args.port is None or args.binary, "--port requires --binary")


def capacity(gate, count=1):
    state = gate.status("local")
    if state["available_slots"] < count:
        raise Busy(state)
    return state


def host_check(root, memory=192, count=1):
    return session.doctor(root, memory, count)


def install(args, root):
    gate = Admission({"local": 192}, 1, 256, lambda: Host.read(root))
    state = capacity(gate)
    cpus = host_check(root)
    installed = session.BUSYBOX.exists()
    require(installed or args.package or args.download,
            "Allow the pinned download with setup --download or use setup --package PATH")
    session.setup(session.BUSYBOX, args.package, allow_download=args.download)
    return dict(event="setup", installed=not installed, verified=True, cpus=cpus,
                host=state["host"], message="Ready. Run ./nanovm app run sample")


def prepare(args, root, read_host=None):
    validate(args)
    require(session.BUSYBOX.exists(), "Run ./nanovm app setup --download first")
    require(hashlib.sha256(file_bytes(session.BUSYBOX, 4*MIB)).hexdigest() == BUSYBOX,
            "BusyBox checksum mismatch. Extract a fresh package")
    initial = oom_count()
    cfg = session.prepare(args, root)
    require(not cfg.get("guest_port") or args.allow_loopback,
            "HTTP needs an ephemeral host port accessible to other local users. Use --allow-loopback on a private host")
    require(not args.warm_seed or cfg.get("ready_file") == "ready",
            "--warm-seed requires the WarmSeed file protocol")
    memory = cfg["memory_mib"]
    cpus = session.admission_width(len(os.sched_getaffinity(0)))
    budget = args.budget_mib if args.budget_mib is not None else cpus * (memory+64)
    gate = Admission({"local": memory}, cpus, budget, read_host or (lambda: Host.read(root)))
    require(gate.initial == initial, "Host OOM during preparation")
    capacity(gate)
    host_check(root, memory)
    config = SimpleNamespace(app="local", output=root, fork_clock=True, private_socket=True,
                             kernel=ROOT/"guest/kernel", archive=root/"image/guest.cpio.gz",
                             server=ROOT/"nanovm-control-plane", worker=ROOT/"nanovm-vmm-child",
                             jailer=ROOT/"nanovm-jailer")
    return cfg, initial, gate, config


def proof(row):
    # A guest response can contain private material or terminal escapes.
    row = row.copy()
    if "ready" in row:
        row["response_sha256"] = hashlib.sha256(row.pop("ready").encode()).hexdigest()
    return row


def once(args, root, progress, read_host):
    cfg, initial, gate, config = prepare(args, root, read_host)
    result = {}
    def control(api, app, memory):
        s = session.Session(api, cfg, args.name == "sample" or args.warm_seed, root, initial, gate,
                            lambda event, **fields: result.update(fields), private=True)
        progress("Starting the app and saving its warm state…")
        cancel = threading.Event()
        with s.reserve(cancel):
            s.capture()
        progress("Checking a fresh guest and its first response…")
        with s.reserve(cancel):
            result.update(proof(s.worker(cancel)))
    run_private(config, cfg["memory_mib"], "initramfs", control, initial)
    return dict(event="completed", app=args.name, verified=1, ready=0, cleaned=True,
                message=f"{args.name} passed its check and stopped.", result=result)


def failure(exc):
    if isinstance(exc, Busy):
        s = exc.status
        reason = s["reason"]
        advice = {"session": "Check app status after the other operation finishes",
                  "ram": "Free memory", "disk": "Free disk space", "pressure": "Wait for host pressure to settle",
                  "workers": "Choose fewer instances", "budget": "Use fewer instances or a larger memory budget"}
        return 75, dict(event="capacity", capacity=s, requested=1, admitted=0, ready=0, reason=reason,
                        message=f"{advice.get(reason, 'Wait for capacity')} and try again.")
    if isinstance(exc, KeyboardInterrupt):
        return 130, dict(event="cancelled", message="Interrupted. Check app status before retrying.")
    if isinstance(exc, HTTPError):
        return 1, dict(event="error", message=f"Local guest operation failed (HTTP {exc.code}). Check your app.")
    if isinstance(exc, (TimeoutError, session.DeadlineExceeded)):
        return 124, dict(event="timeout", message="Deadline exceeded. Check app status.")
    if isinstance(exc, FileNotFoundError):
        return 1, dict(event="error", message="File missing. Check your input paths and the extracted package.")
    return 1, dict(event="error", message=str(exc) if isinstance(exc, (ValueError, RuntimeError))
                   else "Local operation failed. Check package permissions and run ./nanovm local doctor.")


def main(argv):
    os.umask(0o077)
    machine = "--json" in argv
    def progress(line):
        if not machine:
            print(line, file=sys.stderr, flush=True)
    try:
        args = parser().parse_args(argv)
        require(platform.system() == "Linux" and platform.machine() == "x86_64" and os.geteuid() != 0,
                "Use a regular Linux x86-64 account with KVM access")
        require(1 <= args.timeout <= 300, "Choose --timeout between 1 and 300 seconds")
        progress("Checking local files and available resources…")
        verify()
        with open(os.devnull, "w") as log, contextlib.redirect_stdout(log):
            if args.action == "setup" or getattr(args, "once", False):
                with tempfile.TemporaryDirectory(dir="/var/tmp", prefix="nvm-app-") as folder:
                    root = Path(folder)
                    with session.wall_limit(args.timeout):
                        if args.action == "setup":
                            output = install(args, root)
                        else:
                            import managed
                            with managed.transient(args):
                                output = once(args, root, progress, lambda: managed.available(root))
                code = 0
            else:
                import managed
                with session.wall_limit(args.timeout):
                    code, output = managed.command(args, progress)
    except (KeyboardInterrupt, Exception) as exc:
        code, output = failure(exc)
    if machine:
        print(json.dumps(output, sort_keys=True))
    else:
        print(output["message"], file=sys.stderr if code else sys.stdout)
    return code
