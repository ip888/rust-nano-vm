"""Bounded execution of trusted synthetic workload templates."""
import json
import time
from concurrent.futures import CancelledError, FIRST_COMPLETED, ThreadPoolExecutor, wait
from pathlib import Path

from static_image import check, file_bytes, unique


STATIC = ["go", "rust"]
CATALOGUE = STATIC * 2 + ["python"] + STATIC * 2 + ["node"]


class Retryable(Exception):
    """The adapter cleaned up and knows replaying this job ID is safe."""


def load_jobs(path):
    manifest = json.loads(file_bytes(Path(path), 4096), object_pairs_hook=unique)
    check(type(manifest) is dict and set(manifest) == {"templates", "count"},
          "expected templates and count")
    templates, count = manifest["templates"], manifest["count"]
    check(templates in (STATIC, CATALOGUE), "expected a supported demo template sequence")
    check(type(count) is int and 1 <= count <= 50, "count must be 1..50")
    return [{"id": f"job-{i:03}", "template": templates[(i - 1) % len(templates)], "value": i}
            for i in range(1, count + 1)]


def _attempts(job, deadline, retries, invoke, cancel):
    for attempt in range(1, retries + 2):
        if cancel.is_set():
            raise CancelledError()
        if time.monotonic() >= deadline:
            raise TimeoutError(job["id"])
        try:
            result = invoke(job.copy(), attempt, deadline, cancel)
        except Retryable:
            if attempt > retries:
                raise
            continue
        if time.monotonic() >= deadline:
            raise TimeoutError(job["id"])
        check(type(result) is dict, "expected a validated result object")
        json.dumps(result, allow_nan=False)
        return dict(job, attempts=attempt, result=result)


def execute(jobs, workers, timeout, retries, invoke, cancel):
    """Run at most workers jobs at once, in submission order.

    The budget starts at submission to a free slot and includes any retry.
    invoke must bound its own I/O, honor cancellation and clean up before
    returning or raising. A fatal error cancels the batch and waits for
    in-flight cleanup before propagating. No partial success is returned.
    """
    check(type(workers) is int and workers in (1, 2, 4), "workers must be 1, 2 or 4")
    check(type(timeout) in (int, float) and 0 < timeout <= 300, "invalid job timeout")
    check(type(retries) is int and retries in (0, 1), "retries must be 0 or 1")
    check(type(jobs) is list and 1 <= len(jobs) <= 50, "expected 1..50 jobs")
    seen = set()
    for job in jobs:
        check(type(job) is dict and set(job) == {"id", "template", "value"}, "invalid job")
        value = job["value"]
        check(type(value) is int and 1 <= value <= 50 and job["id"] == f"job-{value:03}"
              and job["template"] in CATALOGUE, "invalid job identity or template")
        check(job["id"] not in seen, "duplicate job ID")
        seen.add(job["id"])

    jobs = [job.copy() for job in jobs]
    pending, results = {}, []
    with ThreadPoolExecutor(max_workers=workers) as pool:
        try:
            while len(results) < len(jobs):
                if cancel.is_set():
                    raise CancelledError()
                while len(pending) < workers and len(results) + len(pending) < len(jobs):
                    job = jobs[len(results) + len(pending)]
                    deadline = time.monotonic() + timeout
                    future = pool.submit(_attempts, job, deadline, retries, invoke, cancel)
                    pending[future] = (deadline, job["id"])
                remaining = min(pending.values())[0] - time.monotonic()
                done, _ = wait(pending, timeout=min(0.05, max(0, remaining)),
                               return_when=FIRST_COMPLETED)
                for future in done:
                    results.append(future.result())
                    del pending[future]
                # A fast peer may have completed while another job timed out.
                # Check all occupied slots before dispatching any more work.
                for future, (deadline, job_id) in pending.items():
                    if not future.done() and time.monotonic() >= deadline:
                        raise TimeoutError(job_id)
            if cancel.is_set():
                raise CancelledError()
        except BaseException:
            cancel.set()
            for future in pending:
                future.cancel()
            raise

    results.sort(key=lambda row: row["id"])
    attempts = sum(row["attempts"] for row in results)
    return {"workers": workers, "jobs": len(jobs), "attempts": attempts,
            "retries": attempts - len(jobs), "succeeded": len(results),
            "failed": 0, "results": results}
