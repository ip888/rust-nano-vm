"""Synthetic storage proof. Local Docker only, no port, host mount or persistent volume."""
import argparse
from contextlib import contextmanager
from dataclasses import asdict
import hashlib
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import threading
import time
from uuid import UUID, uuid4

import documents
from execution import Request
from invoice import fixtures
from lease_client import Client, Lease
from smoke import require

MIGRATION = "92a76d29df06ccfceea1db6602c490c124ef2ba419dcd904be45d33ba8232adb"
DOCKER = ["docker", "-H", "unix:///var/run/docker.sock"]


def docker(*args, data="", timeout=35):
    return subprocess.run([*DOCKER, *args], text=True, input=data, stdout=subprocess.PIPE,
                          check=True, timeout=timeout).stdout.strip()


class Database:
    def __init__(self, cid):
        self.cid = cid

    def execute(self, *args, **kw):
        return docker("exec", "-i", self.cid, *args, **kw)

    def server(self, action):
        self.execute("pg_ctl", "-D", "/tmp/pg", "-l", "/tmp/log", "-o",
                     "-h '' -k /tmp -c shared_buffers=12MB -c max_connections=8 "
                     "-c max_wal_size=64MB -c min_wal_size=32MB", "-w", action)

    def sql(self, query, **values):
        # psql quotes every variable as a literal in the fixed SQL statements.
        args = [x for k, v in values.items() for x in ("-v", f"{k}={v}")]
        return self.execute("psql", "-XqAt", "-v", "ON_ERROR_STOP=1", "-h", "/tmp",
                            "-d", "postgres", *args, data=query, timeout=120)


@contextmanager
def isolated(image, migration):
    require(re.fullmatch("sha256:[0-9a-f]{64}", image), "use a trusted cached postgres:17 image ID")
    source = migration.read_bytes()
    require(hashlib.sha256(source).hexdigest() == MIGRATION, "expected pinned Document Pipeline V2")
    require(docker("image", "inspect", "--format", "{{.Id}}", "postgres:17") == image,
            "local postgres:17 image mismatch")
    label = "app.nanovm.document-proof=" + uuid4().hex
    launched = False
    try:
        cid = docker("run", "--label", label, "--pull=never", "--rm", "-d", "--network=none", "--read-only",
                     "--cap-drop=ALL", "--security-opt=no-new-privileges", "--user=postgres",
                     "--tmpfs=/var/lib/postgresql/data:rw,noexec,nosuid,nodev,size=4m",
                     "--tmpfs=/tmp:rw,noexec,nosuid,nodev,mode=1777,size=160m",
                     "--memory=256m", "--memory-swap=256m", "--pids-limit=48",
                     "--entrypoint=sleep", image, "900")
        require(re.fullmatch("[0-9a-f]{64}", cid), "invalid Docker receipt")
        launched = True
        db = Database(cid)
        db.execute("initdb", "--no-locale", "-D", "/tmp/pg", "--auth-local=peer", "--auth-host=reject")
        db.server("start")
        require(db.sql("show server_version_num;").startswith("17"), "expected PostgreSQL 17")
        db.sql(source.decode("utf8"))
        db.sql(Path(__file__).with_suffix(".sql").read_text())
        yield db
    finally:
        # Reconcile only this invocation's random label, even when the
        # docker run client was interrupted before returning its ID.
        cleanup(label, launched)


def cleanup(label, launched):
    deadline = time.monotonic() + 12
    while True:
        rows = docker("ps", "-a", "--no-trunc", "--filter", "label="+label,
                      "--format", "{{.ID}} {{.State}}", timeout=5).splitlines()
        # If launch failed, watch the full window for a late daemon response.
        if not rows and (launched or time.monotonic() >= deadline):
            return
        require(time.monotonic() < deadline, "disposable DB still present")
        for row in rows:
            receipt, state = row.split()
            require(re.fullmatch("[0-9a-f]{64}", receipt), "invalid Docker receipt")
            try:
                if state in ("created", "exited", "dead"):
                    docker("container", "rm", receipt, timeout=5)
                elif state != "removing":
                    docker("stop", "--time=2", receipt, timeout=5)
            except subprocess.CalledProcessError:
                # --rm may race the explicit operation. Confirm via fresh listing.
                pass
        time.sleep(0.25)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def binding(job, key):
    config = json.dumps(asdict(job), sort_keys=True, separators=(",", ":")).encode()
    return dict(i=UUID(job.job_id), k=key, h=job.input_sha256, c=sha(config))


ARGS = ":'i',:'k',:'h',:'c'"


class Store:
    def __init__(self, db):
        self.db = db

    def transition(self, lease, op, worker="", digest=""):
        query = ("select transition(" + ARGS + ",:'f',:'op',nullif(:'w',''),nullif(:'d',''));")
        return self.db.sql(query, **binding(lease.job, lease.idempotency_key),
                           f=lease.fence, op=op, w=worker, d=digest) == "t"

    def current(self, lease):
        return self.transition(lease, "current")

    def started(self, lease, worker):
        return self.transition(lease, "started", worker)

    def commit(self, lease, result, sha256):
        return self.transition(lease, "completed", result.worker_id, sha256)

    def cancel(self, lease):
        return self.transition(lease, "cancelled")

    def accept(self, job, key):
        result = self.db.sql("select accept_item(" + ARGS + ");", **binding(job, key))
        require(result == job.job_id, "intake mismatch")

    def claim(self, jobs, seconds=90):
        row = self.db.sql("select id,idempotency_key,fence from pipeline_job_claim(:'s');", s=seconds)
        job, key, fence = row.split("|")
        return Lease(jobs[job][0], UUID(key), int(fence))


def recovery(db):
    store = Store(db)
    job = Request("test", str(uuid4()), "analysis", "stage", sha(b"synthetic"))
    key = uuid4()
    jobs = {job.job_id: (job,)}
    store.accept(job, key)
    store.accept(job, key)
    old = store.claim(jobs, 2)
    require(old.fence == 1 and store.started(old, "old"), "initial start")
    db.server("restart")
    db.sql("select pg_sleep(2.1);")
    fresh = store.claim(jobs)
    require(fresh.fence == 2 and not store.current(old) and not store.cancel(old), "reclaim")
    require(not store.transition(old, "completed", "old", sha(b"late")), "late result accepted")
    require(store.current(fresh) and store.cancel(fresh), "cancel")
    store.accept(job, key)
    require(not store.started(fresh, "late") and not store.cancel(fresh), "cancel not terminal")
    require(db.sql("select count(*) from pipeline_job;") == "0", "requeued duplicate")
    receipt = db.sql("select id,token,attempt,worker,outcome,digest from intake;")
    require(receipt == f"{job.job_id}|{key}|2||cancelled|", "wrong cancellation receipt")
    return dict(restart=True, expired_fence=old.fence, recovered_fence=fresh.fence,
                stale_rejected=True, cancelled=1, repeated_intake=2)


def scale(db, count):
    # Storage-only, in one disposable schema. No VM, model, document or network.
    begin = time.monotonic_ns()
    db.sql("""
        create temporary table expected as
          select gen_random_uuid() as i, gen_random_uuid() as k,
                 encode(sha256(convert_to('input-'||n,'UTF8')), 'hex') as h,
                 encode(sha256(convert_to('output-'||n,'UTF8')), 'hex') as d
          from generate_series(1,:'n'::int) n;
        create unique index on expected(i);
        do $$
        declare r record; j pipeline_job; x record;
        begin
          for r in select * from expected loop
            perform accept_item(r.i,r.k,r.h,r.h);
          end loop;
          for r in select * from expected loop
            select * into strict j from pipeline_job_claim(90);
            select * into strict x from expected where i=j.id;
            if not transition(x.i,x.k,x.h,x.h,1,'started',x.i::text,null)
              or not transition(x.i,x.k,x.h,x.h,1,'completed',x.i::text,x.d) then
              raise exception 'lost receipt';
            end if;
          end loop;
          if exists (select 1 from expected e left join intake a on e.i=a.id
                     where a.digest is distinct from e.d or a.outcome is distinct from 'completed')
             or exists (select 1 from pipeline_job) then raise exception 'ledger mismatch'; end if;
        end;
        $$;
    """, n=count)
    return dict(level="sql-only", count=count, completed=count, retries=0, deferred=0,
                peak_vms=0, elapsed_us=(time.monotonic_ns()-begin)//1000)


def batch(db, backend, count, workers, operation, run_id):
    store = Store(db)
    client = Client(backend, store)
    jobs = {}
    # The proof uses only synthetic jobs. No credentials or SQL clients in the snapshot.
    for index, inv in enumerate(fixtures(count)):
        mode = "stage" if index % 2 else "pipeline"
        payload = inv.document().encode()
        job = Request(run_id, str(uuid4()), mode, mode, sha(payload), 90000)
        key = uuid4()
        store.accept(job, key)
        jobs[job.job_id] = job, key, payload, inv
    stop = threading.Event()

    def dispatch():
        start = time.monotonic_ns()
        lease = store.claim(jobs, 120)
        job, key, payload, inv = jobs[lease.job.job_id]
        require(lease.idempotency_key == key and lease.fence == 1, "unexpected lease")
        value, delays = client.submit(lease, payload, stop, time.monotonic()+90)
        expected = inv.expected()
        verdict = ("review" if any(expected[2:]) else "accept") if job.operation == "pipeline" else None
        require(json.loads(value.output) == dict(values=list(expected), decision=verdict), "oracle")
        return dict(job=asdict(job), worker_id=value.worker_id, output_sha256=sha(value.output),
                    fence=lease.fence, key=str(key), deferrals=delays,
                    quota_refusals=delays.count("fork_quota"), first_us=value.first_result_us,
                    service_us=(time.monotonic_ns()-start)//1000)

    from concurrent.futures import ThreadPoolExecutor
    rows = []
    with ThreadPoolExecutor(max_workers=workers) as pool:
        try:
            while len(rows) < count:
                capacity = backend.status()["capacity"]
                if not capacity["available_slots"]:
                    raise RuntimeError("pre-claim capacity unavailable")
                width = min(capacity["available_slots"], workers, count-len(rows))
                futures = [pool.submit(dispatch) for _ in range(width)]
                rows.extend(f.result() for f in futures)
        except BaseException:
            stop.set()
            backend.cancel_all()
            raise
    receipts = {r["job"]["job_id"]+"|"+r["key"]+"|"+r["worker_id"]+"|"+r["output_sha256"] for r in rows}
    require(len(receipts) == count and {r["job"]["job_id"] for r in rows} == jobs.keys(), "duplicate")
    db.server("restart")
    for job, key, *_ in list(jobs.values())[:1]:
        store.accept(job, key)
    actual = db.sql("select id,token,worker,digest from intake where outcome='completed';")
    require(set(actual.splitlines()) == receipts, "restarted ledger")
    require(db.sql("select count(*) from pipeline_job;") == "0", "queue not empty")
    return rows


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("image")
    parser.add_argument("migration", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--runtime", type=Path, help="run 50 synthetic KVM documents instead of SQL scale")
    parser.add_argument("--workers", type=int, choices=(1, 2, 4), default=2)
    args = parser.parse_args()
    require(os.geteuid() and args.output.is_absolute() and (not args.runtime or args.runtime.is_absolute()),
            "run as regular user with absolute paths")
    os.umask(0o077)
    args.output.mkdir()
    report = dict(image=args.image, migration=MIGRATION)
    with isolated(args.image, args.migration) as db:
        report["version"] = db.sql("select version();")
        report["recovery"] = recovery(db)
        if args.runtime:
            args.budget_mib = 256 * args.workers
            args.jobs, args.operation = 50, "both"
            report["kvm"] = documents.run(args, batch_runner=lambda *a: batch(db, *a))
        else:
            report["storage"] = []
            for n in (100, 200, 1000, 5000):
                result = scale(db, n)
                report["storage"].append(result)
                print(json.dumps(result), flush=True)
    report["removed"] = True
    (args.output/"proof.json").write_text(json.dumps(report, indent=2))


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    main()
