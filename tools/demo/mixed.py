#!/usr/bin/env python3
"""Bounded synthetic jobs on a private KVM fleet or fresh native processes."""
import argparse
import json
import os
import select
import signal
import subprocess
import threading
import time
from concurrent.futures import CancelledError
from pathlib import Path
from urllib.error import HTTPError

from admission import Admission, Busy, Host, worker_peak
from binary import check_row, now, wait
from mixed_queue import Retryable, execute, load_jobs
from recovery import read, wait_file
from smoke import digest, headroom, oom_count, require, run_private, sync_clock
from static_image import pack

HERE = Path(__file__).resolve().parent
MIB = {"go": 192, "rust": 192, "python": 384, "node": 640}


def remaining(deadline, cancel):
    if cancel.is_set():
        raise CancelledError()
    seconds = deadline - time.monotonic()
    if seconds <= 0:
        raise TimeoutError("job deadline exceeded")
    return min(seconds, 25)


def document(value):
    return [value, 10 * value, 100 + value]


def verify(job, row, seed, seen):
    n = job["value"]
    check_row(row, 1, seed, seen)
    if job["template"] == "go":
        require(row["units"] == n, "wrong quantity")
        expected = n * (125 if n < 25 else 110)
    else:
        expected = 12 * n + 100
    require(type(row["total"]) is int and row["total"] == expected, "wrong total")
    return expected


def native(root, job, attempt, deadline, cancel):
    """Explicit host control. Build and run only the two repository fixtures."""
    lang, n = job["template"], job["value"]
    cwd = root / lang
    command = [cwd / "service", "fixture.txt", "--stdio"] if lang == "go" else [cwd / "worker"]
    query = f"/quote/{n}" if lang == "go" else "/document/" + ",".join(map(str, document(n)))
    start = now()
    with subprocess.Popen(command, cwd=cwd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          env={"NANOVM_DEMO_STDIO": "1", "PATH": os.defpath}, text=True) as child:
        def request(value):
            child.stdin.write(value + "\n")
            child.stdin.flush()
            require(select.select([child.stdout], [], [], remaining(deadline, cancel))[0],
                    "native response timeout")
            return json.loads(child.stdout.readline())

        try:
            seen = set()
            row = request("/")
            check_row(row, 0, row["seed"], seen)
            ready = now()
            total = verify(job, request(query), row["seed"], seen)
            end = now()
            child.stdin.close()
            require(child.wait(timeout=remaining(deadline, cancel)) == 0, "native exit")
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=5)
    return dict(ready_us=ready-start, first_result_us=end-start, delete_us=now()-end, total=total)


def catalogue(row, lang):
    require(row["app"] == lang and row["rows_in_memory"] == 300000
            and row["cheapest"] == "product-0", "wrong catalogue")
    return row


def probe(api, vm, lang, deadline, cancel):
    if lang == "rust":
        return json.loads(wait_file(api, vm, "/tmp/ready", remaining(deadline, cancel), cancel))

    def ready():
        remaining(deadline, cancel)
        return api(f"/vms/{vm}/ports/8080")
    row = wait(ready, remaining(deadline, cancel))
    if lang in ("python", "node"):
        catalogue(row, lang)
    return row


def boot(api, lang):
    ports = [] if lang == "rust" else [{"guest_port": 8080}]
    vm = api("/vms", "POST", {"template": lang, "memory_mib": MIB[lang],
                               "port_forwards": ports})["id"]
    api(f"/vms/{vm}/start", "POST")
    return vm


class _QuotaPause(Exception):
    """A peer hit quota while we were queued. No request has been sent."""


class Fleet:
    def __init__(self, api, args, initial):
        self.api, self.args, self.initial = api, args, initial
        self.lock = threading.Lock()
        # A fleet list walks VM IDs and looks up each worker. Never delete
        # a sibling between those two operations.
        self.inventory = threading.Lock()
        self.seeds, self.snapshots, self.setup = {}, {}, {}
        self.ids, self.nonces = set(), set()
        self.forks = self.active = self.peak = 0
        self.quota_refusals = 0
        self.resume_at = 0.0
        self.gate = getattr(args, "gate", None)

    def prepare(self, lang, cancel):
        if not self.gate:
            return self._prepare(lang, cancel)
        with self.gate.reserve(lang, time.monotonic() + 45, cancel, wait=True):
            return self._prepare(lang, cancel)

    def _prepare(self, lang, cancel):
        headroom(self.args.output, MIB[lang])
        require(oom_count() == self.initial, "host OOM")
        start = now()
        vm = boot(self.api, lang)
        try:
            sync_clock(self.api, vm)
            row = probe(self.api, vm, lang, time.monotonic() + 45, cancel)
            ready = now()
            if lang in ("go", "rust"):
                self.seeds[lang] = row["seed"]
                check_row(row, 0, row["seed"], self.nonces)
                if lang == "rust":
                    r = self.api(f"/vms/{vm}/exec", "POST", {
                        "program": "/nanovm/busybox", "args": ["sh", "-ec",
                            "[ ! -e /tmp/fork-ack ] && [ ! -L /tmp/fork-ack ]"],
                        "timeout_ms": 3000})
                    require(r["exit_code"] == 0, "stale acknowledgment")
            else:
                require(row["requests_served"] == 1, "unexpected catalogue seed")
                self.nonces.add(row["token"])
            before = now()
            self.snapshots[lang] = self.api(f"/vms/{vm}/snapshot", "POST")["id"]
            self.setup[lang] = dict(parent_ready_us=ready-start, snapshot_us=now()-before)
            if self.gate:
                self.gate.observe(lang, worker_peak(vm))
        finally:
            self.api(f"/vms/{vm}", "DELETE")

    def work(self, api, vm, job, deadline, cancel):
        lang, n = job["template"], job["value"]
        if lang == "go":
            return api(f"/vms/{vm}/ports/8080/quote/{n}")
        if lang == "rust":
            payload = "\n".join(map(str, document(n))).encode()
            # Publish the complete file atomically to the polling worker.
            written = api(f"/vms/{vm}/files", "POST", {
                "path": "/tmp/input", "content": list(payload), "mode": 0o644})
            require(written["bytes"] == len(payload), "incomplete input")
            r = api(f"/vms/{vm}/exec", "POST", {
                "program": "/nanovm/busybox", "args": ["mv", "/tmp/input", "/tmp/document1"],
                "timeout_ms": 3000})
            require(r["exit_code"] == 0, "document submission failed")
            return json.loads(wait_file(api, vm, "/tmp/out1", remaining(deadline, cancel), cancel))
        # This GET increments a counter. Do not poll it for a work result.
        return catalogue(api(f"/vms/{vm}/ports/8080"), lang)

    def admit(self, deadline, cancel):
        # A quota refusal applies to this whole private fleet. In-flight
        # requests finish normally. Pause subsequent admissions, including
        # the retry, without extending anyone's job deadline.
        while True:
            with self.lock:
                delay = self.resume_at - time.monotonic()
            if delay <= 0:
                return
            cancel.wait(min(delay, remaining(deadline, cancel)))

    def fork(self, api, job, deadline, cancel):
        snap = self.snapshots[job["template"]]
        # The unbudgeted path waits here. Budgeted calls wait before
        # reserving, and never sleep on quota with a slot held.
        if not self.gate:
            self.admit(deadline, cancel)
        else:
            with self.lock:
                if self.resume_at > time.monotonic():
                    raise _QuotaPause
        start = now()
        try:
            vm = api(f"/snapshots/{snap}/fork", "POST")["vm"]["id"]
        except HTTPError as exc:
            if exc.code != 429:
                raise
            with exc:
                delay = exc.headers.get("Retry-After", "")
                body = json.loads(exc.read(4096))
            require(body["error"]["code"] == "fork_quota_exceeded"
                    and delay.isdigit() and 1 <= int(delay) <= 300,
                    "unknown rate limit or invalid Retry-After")
            with self.lock:
                self.resume_at = max(self.resume_at, time.monotonic() + int(delay))
                self.quota_refusals += 1
            print(f"{job['id']} fork quota refused, Retry-After {delay}s", flush=True)
            raise Retryable(job["id"]) from exc
        return vm, start, now() - start

    def invoke(self, job, attempt, deadline, cancel):
        if not self.gate:
            return self._invoke(job, attempt, deadline, cancel)
        if job["template"] in self.snapshots:
            self.admit(deadline, cancel)
        # Bound admission separately so saturation is returned to the queue
        # before its outer execution watchdog. Preserve the original deadline.
        now_s = time.monotonic()
        if deadline <= now_s:
            raise TimeoutError("execution deadline")
        admit_by = min(now_s + 5, now_s + (deadline - now_s) / 2)
        admission_us = 0
        while True:
            try:
                with self.gate.reserve(job["template"], admit_by, cancel, wait=True,
                                       job_deadline=deadline) as delay:
                    admission_us += delay
                    row = self._invoke(job, attempt, deadline, cancel)
                    row["admission_us"] = admission_us
                    return row
            except _QuotaPause:
                # Release before waiting and recheck host capacity afterwards.
                # Neither the admission deadline nor the replay budget resets.
                self.admit(admit_by, cancel)

    def _invoke(self, job, attempt, deadline, cancel):
        lang = job["template"]
        warm = lang in self.snapshots

        def api(*args, **kwargs):
            budget = remaining(deadline, cancel)
            timeout = min(kwargs.pop("timeout", budget), budget)
            return self.api(*args, timeout=timeout, **kwargs)

        headroom(self.args.output, MIB[lang])
        require(oom_count() == self.initial, "host OOM")
        sample = {}
        if warm:
            vm, start, sample["fork_api_us"] = self.fork(api, job, deadline, cancel)
        else:
            start = now()
            vm = boot(api, lang)
        sample["start_us"] = start-self.start
        with self.lock:
            self.active += 1
            self.forks += int(warm)
        try:
            with self.inventory:
                live = {v["id"] for v in api("/vms")["vms"] if v["state"] == "running"}
            require(vm in live and len(live) <= self.args.workers, "unexpected guest inventory")
            with self.lock:
                self.peak = max(len(live), self.peak)
            if warm:
                identity = read(api, vm, "/run/nanovm/fork_id").strip()
                with self.lock:
                    require(identity and identity not in self.ids, "duplicate or missing fork ID")
                    self.ids.add(identity)
            sync_clock(api, vm)
            if warm and lang == "rust":
                ack = wait_file(api, vm, "/tmp/fork-ack", remaining(deadline, cancel), cancel)
                require(ack.strip() == identity, "wrong fork acknowledgment")
            row = probe(api, vm, lang, deadline, cancel)
            sample["ready_us"] = now()-start
            try:
                result = self.work(api, vm, job, deadline, cancel)
            except HTTPError as exc:
                # A fresh VM replays only this synthetic, side-effect-free job.
                # A teardown error replaces Retryable and prevents replay.
                if lang != "rust" and exc.code in (502, 503, 504):
                    exc.close()
                    raise Retryable(job["id"]) from exc
                raise
            sample["first_result_us"] = now()-start
            if self.gate:
                self.gate.observe(lang, worker_peak(vm))
            with self.lock:
                if lang in ("go", "rust"):
                    seed = self.seeds.get(lang, row["seed"])
                    if warm and lang == "rust":
                        require(row["seed"] == seed and row["count"] == 0
                                and row["fixture"] == "WarmSeed", "wrong inherited state")
                    else:
                        check_row(row, 0, seed, self.nonces)
                    sample["total"] = verify(job, result, seed, self.nonces)
                else:
                    for offset, data in enumerate((row, result), 1):
                        require(data["requests_served"] == offset + int(warm), "counter mismatch")
                        require(data["token"] and data["token"] not in self.nonces, "reused token")
                        self.nonces.add(data["token"])
                    sample["cheapest"] = result["cheapest"]
        finally:
            with self.inventory:
                before = now()
                self.api(f"/vms/{vm}", "DELETE")
                sample["delete_us"] = now()-before
            with self.lock:
                self.active -= 1
        return sample


def run(args, jobs, templates, initial):
    cancel = threading.Event()
    metrics = {}
    start = now()

    def batch(invoke):
        begin = now()
        summary = execute(jobs, args.workers, args.timeout, args.retries, invoke, cancel)
        metrics.update(summary, setup_us=begin-start, run_us=now()-begin)

    def exercise(api, app, memory):
        fleet = Fleet(api, args, initial)
        if args.mode == "warm":
            for lang in templates:
                fleet.prepare(lang, cancel)
        fleet.start = start
        batch(fleet.invoke)
        for snap in fleet.snapshots.values():
            api(f"/snapshots/{snap}", "DELETE")
        require(not api("/vms")["vms"] and not api("/snapshots")["snapshots"], "inventory leak")
        require(fleet.active == 0 and len(fleet.ids) == fleet.forks, "missing fork evidence")
        if fleet.gate:
            metrics.update(capacity={lang: fleet.gate.status(lang) for lang in templates},
                           deferrals=fleet.gate.deferrals, peak_reserved_slots=fleet.gate.peak)
        metrics.update(forks=fleet.forks, quota_refusals=fleet.quota_refusals,
                       peak_observed_vms=fleet.peak,
                       snapshot_setup=fleet.setup)

    if args.mode == "native":
        batch(lambda *a: native(args.output, *a))
        metrics.update(forks=0, peak_observed_vms=0)
    else:
        run_private(args, 192, "initramfs", exercise, initial, templates=templates)
    elapsed = now()-start
    metrics.update(mode=args.mode, total_us=elapsed, jobs_per_second=round(len(jobs)*1e6/elapsed, 3),
                   cleanup_us=elapsed-metrics["setup_us"]-metrics["run_us"])
    return metrics


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=["warm", "cold", "native"])
    parser.add_argument("output", type=Path, help="new absolute private directory")
    parser.add_argument("--runtime", type=Path, help="verified local build for KVM")
    parser.add_argument("--manifest", type=Path, default=HERE / "mixed.json")
    parser.add_argument("--workers", type=int, choices=(1, 2, 4), default=1)
    parser.add_argument("--timeout", type=int, choices=range(1, 301), default=30, metavar="SECONDS")
    parser.add_argument("--retries", type=int, choices=(0, 1), default=1)
    parser.add_argument("--budget-mib", type=int, help="enable local KVM admission with this aggregate budget")
    parser.add_argument("--catalogues", type=Path, help="trusted local Python and Node archives plus JVM kernel")
    args = parser.parse_args()
    if os.geteuid() == 0 or not args.output.is_absolute():
        parser.error("run unprivileged with a new absolute output path")
    jobs = load_jobs(args.manifest)
    names = sorted({job["template"] for job in jobs})
    extra = bool(set(names) & {"python", "node"})
    if extra != bool(args.catalogues) or (extra and (args.mode == "native" or args.workers != 1)):
        parser.error("catalogue jobs require --catalogues, one worker and KVM mode")
    if args.mode != "native" and not args.runtime:
        parser.error("KVM requires --runtime")
    os.umask(0o077)
    args.output.mkdir(mode=0o700)
    initial = oom_count()
    slots = args.workers
    if args.budget_mib is not None:
        if args.mode == "native" or not 1 <= args.budget_mib <= 65536:
            parser.error("--budget-mib requires KVM and a budget of 1..65536 MiB")
        args.gate = Admission(MIB, slots, args.budget_mib, lambda: Host.read(args.output))
        for name in names:
            state = args.gate.status(name)
            if not state["available_slots"]:
                raise Busy(state)
    headroom(args.output, max(MIB[name] for name in names) * slots)
    begin = now()
    if args.mode != "native":
        bin_dir = args.runtime.absolute() / "bin"
        subprocess.run(["sha256sum", "-c", "SHA256SUMS"], cwd=bin_dir, check=True)
        subprocess.run([bin_dir / "nanovm", "doctor", "--memory-mib",
                        str(max(MIB[name] for name in names) * slots),
                        "--snapshot-dir", args.output], timeout=20, check=True)
        args.app, args.fork_clock = "mixed", True
        args.server = bin_dir / "nanovm-control-plane"
        args.jailer = bin_dir / "nanovm-jailer"
        args.worker = bin_dir / "nanovm-vmm-child"
    templates = {}
    for lang in names:
        if lang in ("go", "rust"):
            path = args.output / lang
            subprocess.run([HERE / "apps/static/build.sh", path, lang], timeout=180, check=True)
            if args.mode != "native":
                packed = args.output / (lang + "-image")
                pack(path / (lang + ".json"), bin_dir / "nanovm-agent", bin_dir / "busybox", packed)
                templates[lang] = bin_dir / "kernel", packed / "guest.cpio.gz"
        else:
            kernel = args.catalogues / "bzImage-jvm" if lang == "python" else bin_dir / "kernel"
            templates[lang] = kernel, args.catalogues / (lang + ".cpio.gz")
    inputs = {name: [digest(path) for path in files] for name, files in templates.items()}
    preparation = now() - begin
    summary = run(args, jobs, templates, initial)
    require(oom_count() == initial, "new OOM")
    summary.update(templates=names, kernel_archive_sha256=inputs, prepare_us=preparation,
                   elapsed_with_prepare_us=now()-begin)
    with (args.output / "summary.json").open("x") as out:
        json.dump(summary, out, indent=2, sort_keys=True)
        out.write("\n")
    summary.pop("results")
    print(json.dumps(summary, sort_keys=True))


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    try:
        main()
    except Busy as error:
        print(json.dumps(error.status))
        raise SystemExit(75) from None
