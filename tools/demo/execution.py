"""Version 1 local execution contract. The caller owns durable intake and scheduling."""
from concurrent.futures import CancelledError
from dataclasses import dataclass
import hashlib
import re
import threading
import time
from typing import Protocol

from admission import Admission, Busy


@dataclass(frozen=True)
class Request:
    run_id: str
    job_id: str
    stage_id: str
    operation: str
    input_sha256: str
    timeout_ms: int = 30000
    version: int = 1

    def __post_init__(self):
        for value in self.key:
            if type(value) is not str or not re.fullmatch(r"[A-Za-z0-9_-]{1,64}", value):
                raise ValueError("invalid run, job or stage ID")
        if (type(self.version) is not int or self.version != 1
                or self.operation not in ("stage", "pipeline")
                or type(self.timeout_ms) is not int or not 1 <= self.timeout_ms <= 120000
                or type(self.input_sha256) is not str
                or not re.fullmatch("[0-9a-f]{64}", self.input_sha256)):
            raise ValueError("unsupported version, operation, timeout or digest")

    @property
    def key(self):
        return self.run_id, self.job_id, self.stage_id


@dataclass(frozen=True)
class Result:
    worker_id: str
    output: bytes
    ready_us: int
    fork_us: int
    first_result_us: int

    def __post_init__(self):
        if (type(self.worker_id) is not str or not re.fullmatch(r"[A-Za-z0-9_-]{1,128}", self.worker_id)
                or type(self.output) is not bytes or not 0 < len(self.output) <= 65536
                or any(type(n) is not int for n in (self.fork_us, self.ready_us, self.first_result_us))
                or not 0 <= self.fork_us <= self.ready_us <= self.first_result_us):
            raise ValueError("invalid worker result")


class Refused(Busy):
    """A verified pre-dispatch refusal. Never raise after creating a guest."""


class Driver(Protocol):
    """Accept only isolated, side-effect-free work. Always tear down before returning."""
    def prepare(self) -> None: ...
    def run(self, job: Request, data: bytes, deadline: float, cancel: threading.Event) -> Result: ...
    def cleanup(self) -> None: ...


class Backend:
    """Bounded in-process idempotency. Reopen a fresh runner after any execution failure."""
    def __init__(self, driver: Driver, gate: Admission, template: str, limit: int = 256):
        if type(limit) is not int or not 1 <= limit <= 5000:
            raise ValueError("session limit must be 1..5000")
        self.driver, self.gate, self.template, self.limit = driver, gate, template, limit
        self.lock = threading.Lock()
        self.state = "new"
        self.requests, self.active, self.results, self.failures = {}, {}, {}, {}
        self.workers = set()

    def prepare(self):
        with self.lock:
            if self.state != "new":
                raise RuntimeError("prepare requires a new session")
            with self.gate.reserve(self.template, time.monotonic() + 45, threading.Event()):
                self.state = "preparing"
                try:
                    self.driver.prepare()
                except BaseException:
                    self.state = "failed"
                    raise
                self.state = "ready"

    def status(self, key=None):
        with self.lock:
            state = self.state
            if key is not None:
                if key in self.active:
                    state = "running"
                elif key in self.results:
                    state = "verified"
                else:
                    state = self.failures.get(key, "unknown")
            capacity = self.gate.status(self.template)
            remaining = self.limit - len(self.requests)
            capacity["available_slots"] = min(remaining, capacity["available_slots"])
            if self.state != "ready" or not remaining:
                capacity.update(status="UNAVAILABLE", retryable=False, reason="session",
                                retry_after_ms=0, available_slots=0)
            return dict(version=1, state=state, capacity=capacity, remaining=remaining)

    def cancel(self, key):
        with self.lock:
            if key not in self.active:
                return False
            self.active[key].set()
            return True

    def cancel_all(self):
        with self.lock:
            self.state = "failed"
            for event in self.active.values():
                event.set()

    def result(self, key):
        with self.lock:
            return self.results[key]

    def submit(self, job: Request, data: bytes, *, deadline: float | None = None) -> Result:
        if (type(job) is not Request or type(data) is not bytes or not 0 < len(data) <= 65536
                or hashlib.sha256(data).hexdigest() != job.input_sha256):
            raise ValueError("invalid request or input integrity check failed")
        latest = time.monotonic() + job.timeout_ms / 1000
        deadline = latest if deadline is None else min(latest, deadline)
        key = job.key
        event = threading.Event()
        with self.lock:
            if key in self.requests:
                if self.requests[key] != job:
                    raise ValueError("idempotency conflict")
                if key in self.results:
                    return self.results[key]
                raise RuntimeError("job already submitted, inspect status")
            if self.state != "ready" or len(self.requests) >= self.limit:
                raise RuntimeError("session unavailable or full")
            self.requests[key] = job
            self.active[key] = event
        started = False
        try:
            with self.gate.reserve(self.template, deadline, event):
                started = True
                result = self.driver.run(job, data, deadline, event)
                with self.lock:
                    if event.is_set():
                        raise CancelledError()
                    if time.monotonic() >= deadline:
                        raise TimeoutError("execution deadline")
                    if type(result) is not Result or result.worker_id in self.workers:
                        raise RuntimeError("invalid result or repeated worker identity")
                    self.workers.add(result.worker_id)
                    self.results[key] = result
                    del self.active[key]
                return result
        except BaseException as exc:
            with self.lock:
                self.active.pop(key, None)
                if isinstance(exc, Refused) or (isinstance(exc, Busy) and not started):
                    del self.requests[key]  # No dispatch, safe to defer to the caller.
                else:
                    self.failures[key] = ("cancelled" if isinstance(exc, CancelledError)
                                          else "timeout" if isinstance(exc, TimeoutError) else "failed")
                    self.state = "failed"
                    for sibling in self.active.values():
                        sibling.set()
            raise

    def cleanup(self):
        with self.lock:
            if self.active:
                raise RuntimeError("cancel and join active calls before cleanup")
            if self.state == "closed":
                return
            self.state = "failed"
            self.driver.cleanup()
            self.state = "closed"
