"""Synthetic, offline document stages or whole pipelines on a private KVM fleet."""
import argparse
from concurrent.futures import FIRST_COMPLETED, ThreadPoolExecutor, wait as completed
from dataclasses import asdict
import hashlib
import json
import os
import re
from pathlib import Path
from urllib.error import HTTPError
import secrets
import signal
import subprocess
import threading
import time

from admission import Admission, Busy, Host, worker_peak
from binary import memory_sample, now
from execution import Backend, Refused, Request, Result
from invoice import Invoice, fixtures, response, warm
from mixed import remaining
from recovery import read, wait_file
from smoke import digest, headroom, oom_count, require, run_private, sync_clock
from static_image import pack

HERE = Path(__file__).parent


RUNTIME = {"nanovm", "nanovm-control-plane", "nanovm-vmm-child", "nanovm-jailer",
           "kernel", "busybox", "nanovm-agent"}


def verify_runtime(directory):
    # Require an independently trusted local build and checksum list.
    lines = (directory / "SHA256SUMS").read_text(encoding="ascii").splitlines()
    entries = {}
    for line in lines:
        match = re.fullmatch(r"([0-9a-f]{64}) [ *]([a-z0-9.-]+)", line)
        require(match and match[2] in RUNTIME and match[2] not in entries,
                "invalid runtime manifest")
        entries[match[2]] = match[1]
    require(entries.keys() == RUNTIME, "incomplete runtime manifest")
    for name, expected in entries.items():
        file = directory / name
        require(file.is_file() and not file.is_symlink() and digest(file) == expected,
                "invalid runtime component " + name)


class InvoiceDriver:
    def __init__(self, api, gate):
        self.api, self.gate = api, gate
        self.before_input = None
        self.snapshot = None
        self.inventory = threading.Lock()
        self.peak = self.peak_pss = 0

    def prepare(self):
        self.snapshot, self.setup = warm(self.api, "invoice", 192)

    def run(self, job, data, deadline, cancel):
        def call(*args):
            return self.api(*args, timeout=remaining(deadline, cancel))

        # Only use the bounded synthetic format. Never forward arbitrary text to a guest.
        amount = rb"[0-9]{1,8}\.[0-9]{2}"
        require(re.fullmatch(amount + b" " + amount + b"(?: [a-z]{1,16}=" + amount + b"){3}", data),
                "invalid synthetic document")
        start = now()
        try:
            vm = call(f"/snapshots/{self.snapshot}/fork", "POST")["vm"]["id"]
        except HTTPError as exc:
            if exc.code != 429:
                raise
            with exc:
                delay = exc.headers.get("Retry-After", "")
                body = json.loads(exc.read(4097))
            require(body["error"]["code"] == "fork_quota_exceeded"
                    and re.fullmatch(r"[0-9]{1,3}", delay) and 1 <= int(delay) <= 300,
                    "unexpected rate limit")
            raise Refused(dict(status="BUSY", reason="fork_quota", retryable=True,
                               retry_after_ms=int(delay)*1000, available_slots=0)) from exc
        fork = now() - start
        try:
            with self.inventory:
                live = {r["id"] for r in call("/vms")["vms"] if r["state"] == "running"}
                require(vm in live and len(live) <= self.gate.workers, "inventory mismatch")
                self.peak = max(self.peak, len(live))
            identity = read(call, vm, "/run/nanovm/fork_id").strip().decode("ascii")
            require(re.fullmatch(r"[A-Za-z0-9_-]{1,128}", identity), "invalid fork identity")
            sync_clock(call, vm)
            ack = wait_file(self.api, vm, "/tmp/fork-ack", remaining(deadline, cancel), cancel)
            require(ack.strip() == identity.encode(), "wrong acknowledgment")
            ready = now() - start
            if self.before_input is not None:
                self.before_input(job, identity)
            # Ticket binds this particular job to one private fork.
            binding = [job.run_id, job.stage_id, job.job_id + "-" + secrets.token_hex(16), identity]
            mode = "pipeline" if job.operation == "pipeline" else "all"
            payload = " ".join([*binding, mode, data.decode("ascii")]).encode() + b"\n"
            written = call(f"/vms/{vm}/files", "POST", {
                "path": "/tmp/request", "content": list(payload), "mode": 0o644})
            require(written["bytes"] == len(payload), "short input")
            raw = wait_file(self.api, vm, "/tmp/result", remaining(deadline, cancel), cancel)
            verdict = None
            if mode == "pipeline":
                raw, verdict = raw.rsplit(b" ", 1)
                require(verdict in (b"accept", b"review"), "invalid decision")
                verdict = verdict.decode()
            values = response(raw, binding)
            total, due, *lines = data.decode("ascii").split()
            oracle = Invoice(job.run_id, total, due, tuple(tuple(v.split("=")) for v in lines))
            expected = oracle.expected()
            require(values == expected, "unexpected analysis")
            if mode == "pipeline":
                require(verdict == ("review" if any(expected[2:]) else "accept"), "incorrect decision")
            output = json.dumps(dict(values=values, decision=verdict)).encode()
            result = Result(identity, output, ready, fork, now() - start)
            self.gate.observe("invoice", worker_peak(vm))
            with self.inventory:
                self.peak_pss = max(self.peak_pss, memory_sample(os.getpid())["Pss"])
            return result
        finally:
            with self.inventory:
                self.api(f"/vms/{vm}", "DELETE")

    def cleanup(self):
        if self.snapshot is not None:
            self.api(f"/snapshots/{self.snapshot}", "DELETE")
            self.snapshot = None
        require(not self.api("/vms")["vms"] and not self.api("/snapshots")["snapshots"],
                "residual worker or snapshot")


def batch(backend, count, workers, operation, run_id):
    """Bound the dispatch window. The external application retains the durable queue."""
    source = enumerate(fixtures(count))
    pending, rows = {}, []
    queued = now()
    cancelled = threading.Event()

    def run(index, inv):
        mode = ("stage" if index % 2 else "pipeline") if operation == "both" else operation
        data = inv.document().encode()
        job = Request(run_id, f"doc-{index}", mode, mode, hashlib.sha256(data).hexdigest())
        # Unadmitted work belongs to the caller. Never replay a started VM.
        deadline = time.monotonic() + job.timeout_ms / 1000
        quota = 0
        for attempt in range(11):
            if cancelled.is_set():
                raise RuntimeError("batch cancelled")
            start = now()
            try:
                value = backend.submit(job, data, deadline=deadline)
                break
            except Busy as exc:
                if exc.status.get("retryable") is not True:
                    raise
                quota += isinstance(exc, Refused)
                delay = exc.status["retry_after_ms"] / 1000
                if attempt == 10 or time.monotonic() + delay >= deadline:
                    raise
                cancelled.wait(delay)
        done = now()
        result = json.loads(value.output)
        expected = inv.expected()
        decision = ("review" if any(expected[2:]) else "accept") if mode == "pipeline" else None
        require(tuple(result["values"]) == expected and result["decision"] == decision,
                "incorrect synthetic result")
        require(backend.result(job.key) == backend.submit(job, data), "inconsistent replay")
        return dict(job=asdict(job), worker_id=value.worker_id, wait_us=start-queued,
                    service_us=done-start, quota_refusals=quota, fork_us=value.fork_us, ready_us=value.ready_us,
                    result_us=value.first_result_us, result=result)

    with ThreadPoolExecutor(max_workers=workers) as pool:
        try:
            while len(rows) < count:
                while len(pending) < workers and len(rows) + len(pending) < count:
                    index, inv = next(source)
                    pending[pool.submit(run, index, inv)] = index
                for f in completed(pending, return_when=FIRST_COMPLETED)[0]:
                    rows.append(f.result())
                    del pending[f]
        except BaseException:
            cancelled.set()
            backend.cancel_all()
            for future in pending:
                future.cancel()
            raise
    return sorted(rows, key=lambda r: int(r["job"]["job_id"].split("-")[1]))


def run(args, *, batch_runner=batch):
    initial = oom_count()
    start = now()
    b = args.runtime / "bin"
    headroom(args.output, 192 * args.workers)
    gate = Admission({"invoice": 192}, args.workers, args.budget_mib, lambda: Host.read(args.output))
    require(gate.initial == initial, "OOM during initial checks")
    verify_runtime(b)
    subprocess.run([b / "nanovm", "doctor", "--memory-mib", str(192 * args.workers),
                    "--snapshot-dir", args.output], timeout=20, check=True)
    src = HERE / "apps/invoice"
    subprocess.run(["rustc", "--edition=2021", "--target", "x86_64-unknown-linux-musl",
                    "-C", "relocation-model=static", "-O", src / "worker.rs",
                    "-o", args.output / "worker"], check=True, timeout=120)
    manifest = args.output / "worker.json"
    manifest.write_bytes((src / "worker.json").read_bytes())
    cfg = pack(manifest, b / "nanovm-agent", b / "busybox", args.output / "image")
    require(cfg == dict(binary="worker", args=[], memory_mib=192, ready_file="ready",
                        fixtures=[], fork_ack=True), "unexpected invoice template")
    args.app, args.fork_clock = "invoice", True
    args.server, args.worker, args.jailer = (b / n for n in
        ("nanovm-control-plane", "nanovm-vmm-child", "nanovm-jailer"))
    args.kernel, args.archive = b / "kernel", args.output / "image/guest.cpio.gz"
    require(oom_count() == initial, "OOM during preparation")
    report = dict(version=1, backend="linux-kvm", synthetic=True, workers=args.workers,
                  archive=digest(args.archive), kernel=digest(args.kernel), engine=digest(args.worker),
                  prepare_us=now()-start)

    def exercise(api, app, memory):
        driver = InvoiceDriver(api, gate)
        backend = Backend(driver, gate, app, args.jobs)
        try:
            backend.prepare()
            report["setup"] = driver.setup
            begin = now()
            rows = batch_runner(backend, args.jobs, args.workers, args.operation, secrets.token_hex(12))
            report.update(results=rows, batch_us=now()-begin, peak_vms=driver.peak,
                          sampled_tree_pss_kib=driver.peak_pss, verified=len(rows),
                          capacity=backend.status()["capacity"], deferrals=gate.deferrals, retries=0,
                          quota_refusals=sum(row["quota_refusals"] for row in rows))
        finally:
            backend.cleanup()

    run_private(args, 192, "initramfs", exercise, initial)
    report.update(cleaned=True, elapsed_us=now()-start)
    return report


def main():
    cli = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    cli.add_argument("runtime", type=Path)
    cli.add_argument("output", type=Path)
    cli.add_argument("--workers", type=int, choices=(1, 2, 4), default=1)
    cli.add_argument("--jobs", type=int, choices=range(1, 5001), metavar="1..5000", default=2)
    cli.add_argument("--budget-mib", type=int, default=1024)
    cli.add_argument("--operation", choices=("stage", "pipeline", "both"), default="both")
    args = cli.parse_args()
    if (os.geteuid() == 0 or not args.output.is_absolute() or not args.runtime.is_absolute()
            or not 1 <= args.budget_mib <= 65536):
        cli.error("use absolute paths, a regular account and a positive budget up to 65536 MiB")
    os.umask(0o077)
    args.output.mkdir()
    try:
        report = run(args)
    except Busy as exc:
        print(json.dumps(exc.status))
        raise SystemExit(75) from None
    (args.output / "results.json").write_text(json.dumps(report, indent=2))
    del report["results"]
    print(json.dumps(report))


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    main()
