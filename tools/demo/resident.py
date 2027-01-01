"""Measure concurrent residency. Launch siblings sequentially and keep them live together."""
import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import signal
import subprocess
import threading
import time

import mixed
from admission import Admission, Busy, Host, worker_peak
from binary import check_row, now, wait
from capture_profile import Trace
from documents import verify_runtime
from recovery import read
from smoke import digest, headroom, oom_count, require, run_private, sync_clock


def processes(pid):
    root = Path("/proc") / str(pid)
    try:
        if "nanovm-vmm" in (root / "comm").read_text():
            fields = {}
            for name in ("status", "smaps_rollup"):
                for line in (root / name).read_text().splitlines():
                    key, _, val = line.partition(":")
                    if key in ("VmHWM", "Pss", "Rss", "Pss_Anon", "Pss_File", "Private_Dirty"):
                        fields[key] = int(val.split()[0])
            stat = (root / "stat").read_text().rsplit(")", 1)[1].split()
            fields.update(pid=int(pid), minor=int(stat[7]), major=int(stat[9]))
            for arg in (root / "cmdline").read_bytes().split(b"\0"):
                if arg.endswith(b".sock"):
                    fields["socket"] = os.path.basename(os.fsdecode(arg))
            yield fields
        for children in root.glob("task/*/children"):
            for child in children.read_text().split():
                yield from processes(child)
    except (FileNotFoundError, ProcessLookupError):
        pass


def guest(api, vm):
    data = api(f"/vms/{vm}/exec", "POST", dict(program="/nanovm/busybox",
               args=["cat", "/proc/meminfo"], timeout_ms=3000))
    require(data["exit_code"] == 0, "guest memory probe failed")
    return {k: int(v.split()[0]) for k, v in
            (line.split(":", 1) for line in data["stdout"].splitlines())
            if k in ("MemAvailable", "MemTotal", "Cached", "AnonPages", "Dirty")}


def cpu_us():
    """Cumulative CPU of this runner and children it has waited for."""
    import resource
    usage = [resource.getrusage(who) for who in (resource.RUSAGE_SELF, resource.RUSAGE_CHILDREN)]
    return {field: round(sum(getattr(row, field) for row in usage) * 1e6)
            for field in ("ru_utime", "ru_stime")}


def profile(args, trace, record):
    start = now()
    b = args.runtime / "bin"
    initial = oom_count()
    verify_runtime(b)
    app = args.app
    java = app == "java"
    memory = 256 if java else mixed.MIB[app]
    minimum = args.workers * (memory + 64)
    require(args.budget_mib >= minimum, f"requested width needs at least {minimum} MiB budget")
    headroom(args.output, memory * args.workers)
    require(digest(args.archive) == args.sha256, "archive mismatch")
    args.kernel = b / "kernel"
    args.fork_clock = True
    args.server, args.worker, args.jailer = (b / name for name in
        ("nanovm-control-plane", "nanovm-vmm-child", "nanovm-jailer"))
    # Keep the exact inputs even for a denied run. A controller-only
    # experiment can use identical guest, kernel and worker bytes.
    record.update(app=app, archive=args.sha256, engine=digest(args.worker), kernel=digest(args.kernel),
                  controller=digest(args.server), jailer=digest(args.jailer),
                  memory_mib=memory, workers=args.workers, budget_mib=args.budget_mib, forks=[])
    subprocess.run([b / "nanovm", "doctor", "--memory-mib", str(memory * args.workers),
                    "--snapshot-dir", args.output], check=True, timeout=20)
    gate = Admission({app: memory}, args.workers, args.budget_mib, lambda: Host.read(args.output))
    require(gate.initial == initial, "host OOM during verification")
    capacity = gate.status(app, requested=args.workers)
    if capacity["available_slots"] < args.workers:
        raise Busy(dict(capacity, requested_workers=args.workers))
    cancel = threading.Event()
    ids, seen = set(), set()

    def reserve():
        return gate.reserve(app, time.monotonic()+15, cancel, wait=True)

    def exercise(api, app, memory):
        def jvm(vm, identity, n):
            row = wait(lambda: api(f"/vms/{vm}/ports/8080"), 20) if n == 1 else api(f"/vms/{vm}/ports/8080")
            require(row["sum"] == sum((i*17) % 101 for i in range(4096)) and
                    row["n"] == n and row["id"] == identity and row["nonce"] not in seen,
                    "JVM state, identity or token mismatch")
            seen.add(row["nonce"])
            return row

        def observe(vm):
            gate.observe(app, worker_peak(vm))
            return dict(workers=list(processes(os.getpid())), guest=guest(api, vm))

        with reserve():
            trace.mark("boot")
            before = now()
            ports = [] if app == "rust" else [{"guest_port": 8080}]
            vm = api("/vms", "POST", dict(template=app, memory_mib=memory, port_forwards=ports))["id"]
            try:
                api(f"/vms/{vm}/start", "POST")
                started = now()
                sync_clock(api, vm)
                clock = now()
                if java:
                    first = jvm(vm, "seed", 1)
                else:
                    first = mixed.probe(api, vm, app, time.monotonic()+20, cancel)
                ready = now()
                trace.mark("warmup")
                warm = now()
                if java:
                    record["parent"] = [first, jvm(vm, "seed", 2), jvm(vm, "seed", 3)]
                else:
                    check_row(first, 0, first["seed"], seen)
                record.update(start_us=started-before, clock_us=clock-before,
                              parent_probe_us=ready-before, warmup_us=now()-warm)
                record["before_capture"] = observe(vm)
                if java or app == "rust":
                    ack_path = "/run/nanovm/java/ack" if java else "/tmp/fork-ack"
                    probe = api(f"/vms/{vm}/exec", "POST", dict(program="/nanovm/busybox",
                                args=["sh", "-ec", f"[ ! -e {ack_path} ] && [ ! -L {ack_path} ]"],
                                timeout_ms=3000))
                    require(probe["exit_code"] == 0, "stale acknowledgment")
                trace.mark("capture")
                t = now()
                snap = api(f"/vms/{vm}/snapshot", "POST")["id"]
                record["capture_us"] = now()-t
                trace.mark("captured")
                record["after_capture"] = list(processes(os.getpid()))
                files = list((args.output/"snapshots").rglob("memory.cow"))
                require(len(files) == 1, "expected one RAM image")
                f = files[0].stat()
                record.update(logical_bytes=f.st_size, allocated_bytes=f.st_blocks*512)
            finally:
                api(f"/vms/{vm}", "DELETE")
        trace.mark("keeper")
        record["keeper"] = list(processes(os.getpid()))
        fleet = mixed.Fleet(api, args, initial)
        live = set()
        with ExitStack() as stack:
            for index in range(args.workers):
                stack.enter_context(reserve())
                trace.mark(f"fork-{index+1}")
                begin = now()
                vm = api(f"/snapshots/{snap}/fork", "POST")["vm"]["id"]
                fork = now()-begin
                stack.callback(api, f"/vms/{vm}", "DELETE")
                require(vm not in live, "reused VM")
                live.add(vm)
                identity = read(api, vm, "/run/nanovm/fork_id").strip().decode("ascii")
                require(identity and identity not in ids, "fork identity")
                ids.add(identity)
                sync_clock(api, vm)
                if java or app == "rust":
                    path = "/run/nanovm/java/ack" if java else "/tmp/fork-ack"
                    ack = wait(lambda: read(api, vm, path), 5)
                    require(ack.strip().decode() == identity, "fork acknowledgment")
                if not java:
                    row = mixed.probe(api, vm, app, time.monotonic()+10, cancel)
                    require(row["count"] == 0 and row["seed"] == first["seed"], "dirty sibling")
                item = dict(vm=vm, identity=identity, fork_us=fork, verified_ready_us=now()-begin)
                if java:
                    answer = jvm(vm, identity, 4)
                else:
                    job = dict(template=app, value=index+1)
                    answer = mixed.verify(job, fleet.work(api, vm, job, time.monotonic()+10, cancel),
                                          first["seed"], seen)
                item.update(first_us=now()-begin, since_capture_us=now()-t, answer=answer)
                if java:
                    steady = now()
                    item["second"] = jvm(vm, identity, 5)
                    item["second_us"] = now()-steady
                    require(read(api, vm, "/tmp/worker").decode() == identity, "private scratch file")
                inventory = {r["id"] for r in api("/vms")["vms"] if r["state"] == "running"}
                require(inventory == live, "unexpected live guest set")
                item.update(observe(vm))
                record["forks"].append(item)
            if java:
                for sibling in record["forks"]:
                    for path in ("/tmp/worker", "/run/nanovm/fork_id", "/run/nanovm/java/ack"):
                        require(read(api, sibling["vm"], path).strip().decode() == sibling["identity"],
                                "sibling file mismatch")
            trace.mark("steady")
            time.sleep(0.3)
            record["steady"] = list(processes(os.getpid()))
            trace.mark("teardown")
            end = now()
        api(f"/snapshots/{snap}", "DELETE")
        require(not api("/vms")["vms"] and not api("/snapshots")["snapshots"], "cleanup")
        record["delete_us"] = now()-end

    kind = "initramfs+fork-hook" if java else "initramfs"
    run_private(args, memory, kind, exercise, initial)
    require(not gate.used and not gate.active and len(ids) == args.workers, "reservation leak")
    record.update(elapsed_us=now()-start, cleaned=True, deferrals=gate.deferrals)


def main():
    p = argparse.ArgumentParser(allow_abbrev=False, description=__doc__)
    p.add_argument("app", choices=("go", "rust", "java"))
    for option in ("runtime", "archive", "output"):
        p.add_argument(option, type=Path)
    p.add_argument("--sha256", required=True)
    p.add_argument("--workers", type=int, choices=(1, 2, 4), default=1)
    p.add_argument("--budget-mib", type=int, default=1024)
    a = p.parse_args()
    require(os.geteuid() and all(i.is_absolute() for i in (a.runtime, a.archive, a.output)),
            "use absolute paths as a regular user")
    os.umask(0o077)
    a.output.mkdir()
    trace, record = Trace(), {}
    thread = threading.Thread(target=trace.collect)
    before = cpu_us()
    thread.start()
    try:
        profile(a, trace, record)
    except Busy as exc:
        record["busy"] = exc.status
        print(json.dumps(exc.status))
        raise SystemExit(75) from None
    finally:
        trace.stop.set()
        thread.join()
        trace.mark()
        after = cpu_us()
        record.update(cpu_user_us=after["ru_utime"] - before["ru_utime"],
                      cpu_system_us=after["ru_stime"] - before["ru_stime"])
        (a.output/"trace.json").write_text(json.dumps(trace.rows))
        (a.output/"report.json").write_text(json.dumps(record, indent=2))
        if trace.error:
            raise trace.error


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    main()
