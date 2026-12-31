"""Profile three sequential jobs using the same pinned binaries for all modes."""
import argparse
import hashlib
import json
import os
import signal
import subprocess
import threading
import time
from collections import Counter
from pathlib import Path

import mixed
from smoke import digest, headroom, oom_count, require, run_private
from static_image import file_bytes, pack


def tree(pid, seen, totals):
    if pid in seen:
        return
    seen.add(pid)
    root = Path("/proc") / str(pid)
    try:
        stat = (root / "stat").read_text().rsplit(")", 1)[1].split()
        # Include reaped children only through their parent. Polling can
        # miss a child that exits during traversal, so retain raw samples.
        totals["minor"] += int(stat[7]) + int(stat[8])
        totals["major"] += int(stat[9]) + int(stat[10])
        for line in (root / "io").read_text().splitlines():
            name, value = line.split()
            if name in ("wchar:", "read_bytes:", "write_bytes:"):
                totals[name[:-1]] += int(value)
        worker = "nanovm-vmm" in (root / "comm").read_text()
        for line in (root / "smaps_rollup").read_text().splitlines():
            name, _, value = line.partition(":")
            if name in ("Rss", "Pss"):
                totals[name] += int(value.split()[0])
                if worker:
                    totals["worker_" + name] += int(value.split()[0])
        for children in root.glob("task/*/children"):
            for child in children.read_text().split():
                tree(int(child), seen, totals)
    except (FileNotFoundError, ProcessLookupError):
        pass


def sample():
    row = Counter()
    tree(os.getpid(), set(), row)
    for file, fields in (("meminfo", ("MemAvailable", "Dirty", "Writeback", "Cached")),
                         ("vmstat", ("pswpin", "pswpout", "pgpgin", "pgpgout", "oom_kill"))):
        for line in Path("/proc", file).read_text().splitlines():
            key, val, *_ = line.split()
            if key.rstrip(":") in fields:
                row[key.rstrip(":")] = int(val)
    for kind in ("memory", "io"):
        full = next(s for s in Path("/proc/pressure", kind).read_text().splitlines()
                    if s.startswith("full "))
        row[kind + "_full_avg10"] = float(full.split()[1].split("=")[1])
        row[kind + "_full_us"] = int(full.split()[-1].split("=")[1])
    row["us"] = mixed.now()
    return row


class Trace:
    def __init__(self):
        self.rows = []
        self.lock = threading.Lock()
        self.phase = "prepare"
        self.stop = threading.Event()
        self.error = None

    def mark(self, phase=None):
        with self.lock:
            self.rows.append(dict(sample(), phase=self.phase))
            if phase:
                self.phase = phase

    def collect(self):
        try:
            while not self.stop.wait(0.05):
                self.mark()
        except Exception as error:
            self.error = error


def trial(args, trace, result):
    lang = args.template
    root, b = args.output, args.runtime / "bin"
    initial = oom_count()
    headroom(root, 192)
    start = mixed.now()
    trace.mark()
    tag = root / lang
    # All modes use copies of the same previously built, trusted fixture.
    tag.mkdir()
    exe = "service" if lang == "go" else "worker"
    hashes = file_bytes(args.pins, 4096)
    require(hashlib.sha256(hashes).hexdigest() == args.pins_sha256, "wrong pin file")
    entries = [s.split("  ") for s in hashes.decode("ascii").splitlines()]
    pins = {key: value for value, key in entries}
    require(len(pins) == len(entries), "ambiguous pins")
    result["inputs"] = {}
    for name in (lang + ".json", exe, "fixture.txt"):
        source = args.fixtures / lang / name
        data = file_bytes(source, 32 << 20)
        actual = hashlib.sha256(data).hexdigest()
        require(actual == pins.get(lang + "/" + name), "fixture digest mismatch")
        result["inputs"][name] = actual
        (tag / name).write_bytes(data)
        (tag / name).chmod(0o500 if name == exe else 0o400)
    result["binary"] = digest(tag / exe)
    cancel = threading.Event()

    def cases(invoke):
        for n in range(1, 4):
            trace.mark("job" + str(n))
            job = dict(id=f"job-{n:03}", template=lang, value=n)
            data = invoke(job, 1, time.monotonic() + 30, cancel)
            data["delete_inclusive_us"] = data.pop("delete_us")
            result["cases"].append(data)
        trace.mark("cleanup")

    def exercise(api, app, memory):
        def observe(path, method="GET", *a, **kw):
            if args.guest_sample and method == "DELETE" and path.startswith("/vms/"):
                info = api(path + "/exec", "POST", {"program": "/nanovm/busybox",
                           "args": ["cat", "/proc/meminfo"], "timeout_ms": 3000})
                require(info["exit_code"] == 0, "guest memory sample unavailable")
                fields = dict(line.split()[:2] for line in info["stdout"].splitlines())
                result.setdefault("guest_used_kib", []).append(
                    int(fields["MemTotal:"]) - int(fields["MemAvailable:"]))
            capture = path.endswith("/snapshot") and method == "POST"
            if capture:
                trace.mark("capture")
            call_start = mixed.now()
            reply = api(path, method, *a, **kw)
            api_us = mixed.now() - call_start
            if method == "DELETE":
                result.setdefault("deletes", []).append(dict(path=path, api_us=api_us))
            if capture:
                result["snapshot_api_us"] = api_us
            if capture:
                trace.mark("parent_delete")
                backing, = (root / "snapshots").rglob("memory.cow")
                result["logical_bytes"] = backing.stat().st_size
                result["blocks_at_return"] = backing.stat().st_blocks
            return reply
        fleet = mixed.Fleet(observe, args, initial)
        if args.mode == "warm":
            fleet.prepare(lang, cancel)
            setup = fleet.setup[lang]
            setup["snapshot_inclusive_us"] = setup.pop("snapshot_us")
            result["setup"] = setup
        fleet.start = start
        cases(fleet.invoke)
        for snap in fleet.snapshots.values():
            api(f"/snapshots/{snap}", "DELETE")
        require(not api("/vms")["vms"] and not api("/snapshots")["snapshots"], "inventory leak")
        require(len(fleet.ids) == fleet.forks == (3 if args.mode == "warm" else 0), "wrong fork count")

    if args.mode == "native":
        result["prepare_us"] = mixed.now() - start
        cases(lambda *a: mixed.native(root, *a))
    else:
        subprocess.run(["sha256sum", "--quiet", "-c", "SHA256SUMS"], cwd=b, check=True)
        subprocess.run([b / "nanovm", "doctor", "--memory-mib", "192", "--snapshot-dir", root],
                       check=True, timeout=20)
        pack(tag / (lang + ".json"), b / "nanovm-agent", b / "busybox", root / "packed")
        archive = root / "packed/guest.cpio.gz"
        result["archive"] = digest(archive)
        result["kernel"] = digest(b / "kernel")
        result["engine"] = digest(b / "nanovm-vmm-child")
        args.app, args.fork_clock, args.workers = "mixed", True, 1
        args.server, args.worker, args.jailer = (b / s for s in (
            "nanovm-control-plane", "nanovm-vmm-child", "nanovm-jailer"))
        result["prepare_us"] = mixed.now() - start
        trace.mark("boot")
        run_private(args, 192, "initramfs", exercise, initial, templates={lang: (b / "kernel", archive)})
    result["total_us"] = mixed.now() - start
    require(oom_count() == initial, "new OOM")
    result["cleaned"] = True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pins", type=Path, required=True, help="trusted sha256sum list")
    parser.add_argument("--pins-sha256", required=True, help="independently checked list digest")
    parser.add_argument("--guest-sample", action="store_true", help="sample guest memory before each delete")
    parser.add_argument("mode", choices=("warm", "cold", "native"))
    parser.add_argument("template", choices=("go", "rust"))
    for name in ("runtime", "fixtures", "output"):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    require(os.geteuid() != 0 and all(p.is_absolute() for p in
            (args.runtime, args.fixtures, args.output)), "use absolute paths as a regular user")
    os.umask(0o077)
    args.output.mkdir()
    trace = Trace()
    result = dict(mode=args.mode, template=args.template, cases=[], cleaned=False,
                  guest_sample=args.guest_sample, page_bytes=os.sysconf("SC_PAGE_SIZE"))
    thread = threading.Thread(target=trace.collect)
    thread.start()
    try:
        trial(args, trace, result)
    finally:
        trace.stop.set()
        thread.join()
        trace.mark()
        (args.output / "samples.json").write_text(json.dumps(trace.rows))
        (args.output / "result.json").write_text(json.dumps(result))
    if trace.error:
        raise trace.error
    print(json.dumps(result))


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    main()
