"""Host-only V1 adapter for a caller-owned, fenced document queue."""
from concurrent.futures import CancelledError
from dataclasses import dataclass, replace
import hashlib
import math
import threading
import time
from typing import Protocol
from uuid import UUID

from admission import Busy
from execution import Backend, Request, Result


@dataclass(frozen=True)
class Lease:
    job: Request
    idempotency_key: UUID
    fence: int
    version: int = 1

    def __post_init__(self):
        if (type(self.job) is not Request or type(self.idempotency_key) is not UUID or
                type(self.fence) is not int or not 1 <= self.fence < 2**63 or
                type(self.version) is not int or self.version != 1):
            raise ValueError("invalid lease")

    @property
    def attempt(self):
        # Separate the runner's cache namespace on reclaim. No DB handles,
        # lease authority or externally meaningful intake key in guest input.
        binding = f"{self.job.run_id}/{self.idempotency_key}/{self.fence}".encode()
        return replace(self.job, run_id=hashlib.sha256(binding).hexdigest())


class Queue(Protocol):
    """Short atomic calls. Check the entire binding and DB clock under lock."""
    def current(self, lease: Lease) -> bool: ...
    def started(self, lease: Lease, worker: str) -> bool: ...
    def commit(self, lease: Lease, result: Result, sha256: str) -> bool: ...
    def cancel(self, lease: Lease) -> bool: ...


class Stale(RuntimeError):
    """Ownership lost or already terminal. Never replay a started operation."""


class Client:
    def __init__(self, backend: Backend, queue: Queue):
        self.backend, self.queue = backend, queue
        self.local = threading.local()
        self.hook = self.before_input
        if backend.driver.before_input is not None:
            raise RuntimeError("driver already bound")
        backend.driver.before_input = self.hook

    def cancel(self, lease):
        if type(lease) is not Lease:
            raise ValueError("V1 lease required")
        if self.queue.cancel(lease) is not True:
            return False
        self.backend.cancel(lease.attempt.key)
        return True

    def before_input(self, request, worker):
        """InvoiceDriver calls this synchronously after acknowledgment, before input."""
        state = self.local.state
        lease, cancel, deadline = state[:3]
        if cancel.is_set():
            raise CancelledError()
        if time.monotonic() >= deadline:
            raise TimeoutError("dispatch deadline")
        if state[3] is not None or request != lease.attempt:
            raise RuntimeError("unexpected dispatch")
        state[3] = worker
        if self.queue.started(lease, worker) is not True:
            raise Stale("start rejected")
        if cancel.is_set():
            raise CancelledError()
        if time.monotonic() >= deadline:
            raise TimeoutError("start deadline")

    def submit(self, lease, data, cancel, deadline):
        """Run one already accepted lease. Caller controls claims and heartbeats."""
        if type(lease) is not Lease:
            raise ValueError("V1 lease required")
        if type(deadline) not in (int, float) or not math.isfinite(deadline):
            raise ValueError("finite monotonic deadline required")
        request = lease.attempt
        deadline = min(time.monotonic() + request.timeout_ms / 1000, deadline)
        if type(data) is not bytes or hashlib.sha256(data).hexdigest() != request.input_sha256:
            raise ValueError("input integrity")
        state = [lease, cancel, deadline, None]
        self.local.state = state
        refusals = []
        try:
            for attempt in range(5):
                if cancel.is_set():
                    raise CancelledError()
                if time.monotonic() >= deadline:
                    raise TimeoutError("dispatch deadline")
                if self.queue.current(lease) is not True:
                    raise Stale("inactive lease")
                if cancel.is_set():
                    raise CancelledError()
                if time.monotonic() >= deadline:
                    raise TimeoutError("lease validation deadline")
                if self.backend.driver.before_input is not self.hook:
                    raise RuntimeError("driver hook missing")
                try:
                    value = self.backend.submit(request, data, deadline=deadline)
                except Busy as exc:
                    # Only retry a known refusal before guest creation and
                    # only if Backend discarded its in-flight request.
                    if (state[3] is not None or exc.status.get("retryable") is not True
                            or self.backend.status(request.key)["state"] != "unknown"):
                        raise
                    ms = exc.status["retry_after_ms"]
                    if type(ms) is not int or not 1 <= ms <= 300000:
                        raise ValueError("invalid retry delay") from exc
                    delay = max(ms / 1000, 0.05 * 2**attempt)
                    if attempt == 4 or time.monotonic() + delay >= deadline:
                        raise
                    refusals.append(exc.status["reason"])
                    cancel.wait(delay)
                    continue
                if not state[3] or value.worker_id != state[3] or self.backend.result(request.key) != value:
                    raise RuntimeError("unbound result")
                if cancel.is_set():
                    raise CancelledError()
                if time.monotonic() >= deadline:
                    raise TimeoutError("result deadline")
                digest = hashlib.sha256(value.output).hexdigest()
                if self.queue.commit(lease, value, digest) is not True:
                    raise Stale("commit rejected")
                return value, refusals
        finally:
            del self.local.state
