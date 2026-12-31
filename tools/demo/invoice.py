"""Fan out synthetic invoice analysis to single-use offline KVM clones."""
import argparse
from collections import deque
from contextlib import closing
from dataclasses import dataclass
from decimal import Decimal
import json
import os
from pathlib import Path
import secrets
import signal
import sqlite3

from binary import memory_sample, now, wait
from recovery import read
from smoke import digest, headroom, oom_count, require, run_private, sync_clock
from static_image import pack


MAX_REVISIONS = 2


@dataclass(frozen=True)
class Invoice:
    run_id: str
    total: str
    due: str
    lines: tuple[tuple[str, str], ...]

    def document(self):
        return " ".join([self.total, self.due, *(f"{k}={v}" for k, v in self.lines)])

    def expected(self):
        # Independent oracle for the worker's two-place integer arithmetic.
        amounts = [(k, Decimal(v)) for k, v in self.lines]
        value = sum(v for _, v in amounts)
        return (len(amounts), int(value * 100), int(value != Decimal(self.total)),
                int(value != Decimal(self.due)), int(len(amounts) != len(set(amounts))))


def fixtures(count):
    batch = secrets.token_hex(12)
    for i in range(count):
        lines = (("gear", "0.10"), ("bolt", "0.20"), ("cable", f"{i}.03"))
        if i % 3 == 2:
            lines = (*lines[:2], lines[0])
        total = "0.40" if i % 3 == 2 else f"{i}.33"
        yield Invoice(f"{batch}-{i}", "4.01" if i % 3 == 1 else total,
                      "0.39" if i % 3 == 2 else total, lines)


def checkpoint(db, run, stage, data):
    """Idempotent append. A different result under a committed key is a fault."""
    payload = json.dumps(data, sort_keys=True)
    with db:
        db.execute("INSERT INTO ledger VALUES(?,?,?) ON CONFLICT DO NOTHING", (run, stage, payload))
        row = db.execute("SELECT data FROM ledger WHERE run_id=? AND stage_id=?", (run, stage)).fetchone()
        require(row == (payload,), "conflicting checkpoint")


def pipeline(db, invoices, workers, dispatch):
    """Persist workflow state outside the VM. The sink is only a ledger row."""
    require(workers in (1, 2, 4), "invalid wave limit")
    db.execute("CREATE TABLE ledger(run_id TEXT, stage_id TEXT, data TEXT, PRIMARY KEY(run_id,stage_id))")
    expected = {inv.run_id: list(inv.expected()) for inv in invoices}
    require(len(expected) == len(invoices) > 0, "duplicate or missing run")
    queue = deque((inv, 0) for inv in invoices)
    for inv in invoices:
        checkpoint(db, inv.run_id, "ingest", inv.document())
    revisions = 0
    while queue:
        wave = [queue.popleft() for _ in range(min(workers, len(queue)))]
        for inv, revision in wave:
            checkpoint(db, inv.run_id, f"dispatch-{revision}", "analyze")
        results = dispatch(wave)
        require(len(results) == len(wave), "incomplete fan-in")
        for (inv, revision), result in zip(wave, results):
            checkpoint(db, inv.run_id, f"analyze-{revision}", result)
            if result[0] < len(inv.lines):
                checkpoint(db, inv.run_id, f"review-{revision}", "missing line")
                require(revision < MAX_REVISIONS, "revision limit")
                queue.append((inv, revision + 1))
                revisions += 1
                continue
            require(result == inv.expected(), "incorrect sum or anomaly flags")
            checkpoint(db, inv.run_id, f"review-{revision}", "verified")
            checkpoint(db, inv.run_id, "local-sink", result)
    saved = {run: json.loads(data) for run, data in
             db.execute("SELECT run_id, data FROM ledger WHERE stage_id='local-sink'")}
    require(saved == expected, "fan-in disagrees with source documents")
    return {"completed": len(saved), "revisions": revisions,
            "sum_cents": sum(row[1] for row in saved.values()),
            "flagged": sum(any(row[2:]) for row in saved.values())}


def response(raw, binding):
    # Never persist or print the single-use ticket. Reject cross-run replies.
    fields = raw.decode("ascii").split()
    require(len(fields) == 9 and fields[:4] == binding, "wrong run, stage, ticket or child")
    values = tuple(map(int, fields[4:]))
    require(0 < values[0] <= 3 and values[1] >= 0 and
            all(v in (0, 1) for v in values[2:]), "invalid analysis")
    return values


def warm(api, app, memory):
    start = now()
    vm = api("/vms", "POST", {"template": app, "memory_mib": memory, "port_forwards": []})["id"]
    api(f"/vms/{vm}/start", "POST")
    sync_clock(api, vm)
    require(wait(lambda: read(api, vm, "/tmp/ready"), 15) == b"invoice-v1", "worker unavailable")
    idle = api(f"/vms/{vm}/exec", "POST", {
        "program": "/nanovm/busybox", "args": ["sh", "-ec",
            'for f in /tmp/fork-ack /tmp/request /tmp/result /run/nanovm/fork_id; do '
            '[ ! -e "$f" ] && [ ! -L "$f" ] || exit 1; done; '
            'p=$(/nanovm/busybox cat /run/nanovm/app.pid); /nanovm/busybox kill -0 "$p"; '
            '/nanovm/busybox grep -Eq "^Uid:[[:space:]]+65534[[:space:]]+65534[[:space:]]" /proc/"$p"/status'],
        "timeout_ms": 3000})
    require(idle["exit_code"] == 0, "expected idle, unprivileged worker")
    before = now()
    snapshot = api(f"/vms/{vm}/snapshot", "POST")["id"]
    elapsed = now() - before
    api(f"/vms/{vm}", "DELETE")
    return snapshot, {"parent_ready_us": before - start, "snapshot_us": elapsed}


def exercise(api, app, memory, args, initial, db):
    snapshot, stats = warm(api, app, memory)
    identities, samples = set(), []
    invoices = list(fixtures(args.jobs))
    stats["peak_resident_children"] = 0

    def dispatch(wave):
        headroom(args.output, memory * len(wave))
        require(oom_count() == initial, "new host OOM")
        guests = []
        for inv, revision in wave:
            start = now()
            vm = api(f"/snapshots/{snapshot}/fork", "POST")["vm"]["id"]
            fork_us = now() - start
            identity = read(api, vm, "/run/nanovm/fork_id").strip().decode("ascii")
            require(identity.isprintable() and len(identity.split()) == 1 and identity not in identities,
                    "invalid or repeated identity")
            identities.add(identity)
            sync_clock(api, vm)
            ack = wait(lambda vm=vm: read(api, vm, "/tmp/fork-ack"), 10)
            require(ack.strip() == identity.encode(), "fork acknowledgment mismatch")
            stage = f"analyze-{revision}"
            sample = {"run_id": inv.run_id, "stage_id": stage, "fork_us": fork_us,
                      "ready_us": now() - start}
            # Child-local, single-use correlation only. No external access.
            binding = [inv.run_id, stage, secrets.token_hex(16), identity]
            mode = "omit" if inv == invoices[0] and revision == 0 else "all"
            # Each guest reads once, only after the final newline is visible.
            payload = (" ".join([*binding, mode, inv.document()]) + "\n").encode()
            require(payload.count(b"\n") == 1, "expected a single-line request")
            guests.append((vm, binding, payload, sample, start))

        live = {row["id"] for row in api("/vms")["vms"]}
        require(live == {g[0] for g in guests} and len(live) == len(wave), "child inventory mismatch")
        stats["peak_resident_children"] = max(len(live), stats["peak_resident_children"])
        # Submit every request before collecting any results. No threads or shared guest paths.
        for vm, _, payload, _, _ in guests:
            result = api(f"/vms/{vm}/files", "POST", {
                "path": "/tmp/request", "content": list(payload), "mode": 0o644})
            require(result["bytes"] == len(payload), "incomplete request")
        sampled = memory_sample(os.getpid())
        results = []
        for vm, binding, _, sample, start in guests:
            raw = wait(lambda vm=vm: read(api, vm, "/tmp/result"), 10)
            result = response(raw, binding)
            if binding[:2] == [invoices[0].run_id, "analyze-0"]:
                require(result == (2, 30, 1, 1, 0), "missing deliberate first-stage omission")
            results.append(result)
            sample.update(result_us=now() - start, runner_tree_kib=sampled)
            before = now()
            api(f"/vms/{vm}", "DELETE")
            sample.update(delete_us=now() - before)
            samples.append(sample)
        return results

    counts = pipeline(db, invoices, args.workers, dispatch)
    require(counts["revisions"] == 1 and len(samples) == len(identities) == args.jobs + 1,
            "expected one deliberate omission and a fresh revision")
    api(f"/snapshots/{snapshot}", "DELETE")
    require(not api("/vms")["vms"] and not api("/snapshots")["snapshots"], "inventory leak")
    return {**stats, **counts, "forks": len(samples), "samples": samples}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bin", type=Path)
    parser.add_argument("work", type=Path)
    parser.add_argument("--jobs", type=int, choices=range(1, 51), default=6)
    parser.add_argument("--workers", type=int, choices=(1, 2, 4), default=1)
    args = parser.parse_args()
    require(os.geteuid() != 0, "use an unprivileged account")
    initial = oom_count()
    start = now()
    args.output = args.work / "trial"
    cfg = pack(args.work / "worker.json", args.bin / "nanovm-agent", args.bin / "busybox", args.output)
    require(cfg.get("ready_file") == "ready" and cfg["fork_ack"] and not cfg["fixtures"]
            and not cfg["args"] and cfg["binary"] == "worker", "expected offline invoice template")
    args.server = args.bin / "nanovm-control-plane"
    args.worker = args.bin / "nanovm-vmm-child"
    args.jailer = args.bin / "nanovm-jailer"
    args.kernel = args.bin / "kernel"
    args.archive = args.output / "guest.cpio.gz"
    args.app = "invoice"
    args.fork_clock = True
    memory = cfg["memory_mib"]
    headroom(args.output, memory * args.workers)
    summary = {"model": "stub", "jobs": args.jobs, "workers": args.workers,
               "image_sha256": digest(args.archive), "kernel_sha256": digest(args.kernel)}

    with closing(sqlite3.connect(args.output / "ledger.db")) as db:
        def run(api, app, memory):
            summary.update(exercise(api, app, memory, args, initial, db))
        run_private(args, memory, "initramfs", run, initial)

    summary["elapsed_us"] = now() - start
    with (args.output / "summary.json").open("x") as output:
        json.dump(summary, output, sort_keys=True, indent=2)
    print(json.dumps({k: v for k, v in summary.items() if k != "samples"}, sort_keys=True))


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    main()
