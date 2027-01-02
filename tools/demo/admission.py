"""Per-runner backpressure for the private Linux fleet. No host configuration changes."""
from concurrent.futures import CancelledError
from contextlib import contextmanager
from dataclasses import asdict, dataclass
import math
import os
from pathlib import Path
import shutil
import threading
import time


@dataclass(frozen=True)
class Host:
    available_mib: int
    swap_free_mib: int
    disk_free_mib: int
    memory_full_avg10: float
    oom_kills: int

    @classmethod
    def read(cls, directory):
        info = dict(line.split()[:2] for line in Path("/proc/meminfo").read_text().splitlines())
        pressure = next(row for row in Path("/proc/pressure/memory").read_text().splitlines()
                        if row.startswith("full "))
        kills = next(row for row in Path("/proc/vmstat").read_text().splitlines()
                     if row.startswith("oom_kill "))
        return cls(int(info["MemAvailable:"]) // 1024, int(info["SwapFree:"]) // 1024,
                   shutil.disk_usage(directory).free // 2**20,
                   float(pressure.split()[1].split("=")[1]), int(kills.split()[1]))


def worker_peak(vm):
    """Best effort VmHWM of our live child for this VM. Missing data never lowers a budget."""
    stack = [Path("/proc") / str(os.getpid())]
    seen = set()
    while stack:
        root = stack.pop()
        if root in seen:
            continue
        seen.add(root)
        try:
            argv = (root / "cmdline").read_bytes().split(b"\0")
            if (argv[0].endswith(b"nanovm-vmm-child") and
                    any(a.endswith(f"/vm-{vm}.sock".encode()) for a in argv)):
                for line in (root / "status").read_text().splitlines():
                    if line.startswith("VmHWM:"):
                        return (int(line.split()[1]) + 1023) // 1024
            for children in root.glob("task/*/children"):
                stack.extend(Path("/proc") / pid for pid in children.read_text().split())
        except OSError:
            continue
    return None


class Busy(Exception):
    def __init__(self, status):
        super().__init__(status["reason"])
        self.status = status


@dataclass
class _Wait:
    name: str
    deadline: float
    cancel: threading.Event
    skips: int = 0


class Admission:
    """Reserve under a single lock before launch. Hold through guest deletion."""

    def __init__(self, memory, workers, budget_mib, read, *, clock=time.monotonic):
        if (type(workers) is not int or workers not in (1, 2, 4)
                or type(budget_mib) is not int or not 1 <= budget_mib <= 65536
                or not memory or any(type(n) is not int or not 1 <= n <= 4096 for n in memory.values())):
            raise ValueError("invalid worker limit, memory budget or template reservation")
        self.memory = dict(memory)
        self.high = {key: 0 for key in memory}
        self.workers, self.budget = workers, budget_mib
        self.read, self.clock = read, clock
        self.initial = read().oom_kills
        self.lock = threading.Lock()
        self.healthy_since = None
        self.paused = False
        self.used = self.active = self.peak = self.deferrals = 0

        self.holders = {}
        self.waiters = {}
        self.changed = threading.Event()

    def _notify(self):
        # Rotate under the same lock as the capacity sample. An old event
        # stays set even if a release happens just before the waiter parks.
        if self.waiters:
            self.changed.set()
            self.changed = threading.Event()

    @staticmethod
    def _park(changed, cancel, seconds):
        # Event has no wait-any. Bound cancellation latency without sampling
        # procfs more often while host pressure is unchanged.
        end = time.monotonic() + seconds
        while not cancel.is_set():
            left = end - time.monotonic()
            if left <= 0 or changed.wait(min(0.05, left)):
                return

    def _cost(self, name):
        return max(self.memory[name], self.high[name]) + 64

    def _recount(self):
        self.active = len(self.holders)
        self.used = sum(self._cost(name) for name, _ in self.holders.values())

    def observe(self, name, mib):
        if mib is not None:
            if type(mib) is not int or mib <= 0:
                raise ValueError("invalid observed memory")
            with self.lock:
                self.high[name] = max(self.high[name], mib)
                self._recount()

    def _view(self, name, ticket=None, bypass=None, requested=1):
        host = self.read()
        if host.oom_kills != self.initial:
            raise RuntimeError("host OOM count changed, stop the runner")
        now = self.clock()
        if not 0 <= host.memory_full_avg10 < 1 or host.swap_free_mib < 4096:
            self.paused = True
            self.healthy_since = None
        elif self.paused:
            if host.memory_full_avg10 > 0.5:
                self.healthy_since = None
            elif self.healthy_since is None:
                self.healthy_since = now
            elif now - self.healthy_since >= 2:
                self.paused = False

        # Reserve full RAM plus worker overhead even if a sparse guest was tiny.
        cost = self._cost(name)
        limits = {"pressure": 0 if self.paused else self.workers,
                  "workers": self.workers - self.active,
                  "budget": (self.budget - self.used) // cost,
                  "ram": (host.available_mib - 1350 - self.used) // cost,
                  "disk": (host.disk_free_mib - 1750 - self.used) // cost}
        # An older waiter gets first refusal if it fits. Allow two bypasses
        # before draining active reservations for a larger feasible waiter.
        # A request that could not fit even when idle cannot block the queue.
        idle = min(self.budget, host.available_mib - 1350, host.disk_free_mib - 1750)
        bypass = [] if bypass is None else bypass
        if min(limits.values()) > 0:
            for key, pending in self.waiters.items():
                if key is ticket:
                    break
                if pending.deadline <= now or pending.cancel.is_set():
                    continue
                older = self._cost(pending.name)
                if older > idle:
                    continue
                if older <= idle - self.used or pending.skips >= 2:
                    limits["turn"] = 0
                    break
                bypass.append(pending)
        slots = max(0, min(limits.values()))
        stale = sum(now >= end for _, end in self.holders.values())
        ready = slots >= requested
        permanent = self.budget < requested * cost or self.workers < requested
        reason = min(limits, key=limits.get)
        if permanent:
            reason = "budget" if self.budget < requested * cost else "workers"
        return dict(status="READY" if ready else "BUSY", retryable=not ready and not permanent,
                    reason=None if ready else reason,
                    retry_after_ms=0 if ready or permanent else 500, available_slots=slots, active=self.active,
                    budget_mib=self.budget, reserved_mib=self.used, next_mib=cost,
                    waiting=len(self.waiters), stale_reservations=stale,
                    observed_peak_mib=self.high[name], template=name, host=asdict(host))

    def status(self, name, *, requested=1):
        if type(requested) is not int or requested not in (1, 2, 4):
            raise ValueError("invalid requested width")
        with self.lock:
            return self._view(name, requested=requested)

    def additional(self, name, count):
        """Additional reservations for a live group, e.g. three for 1 → 4."""
        if type(count) is not int or not 1 <= count <= 4:
            raise ValueError("invalid increment")
        with self.lock:
            state = self._view(name, requested=count)
            if self.active + count > self.workers or self.used + count*state["next_mib"] > self.budget:
                reason = "workers" if self.active + count > self.workers else "budget"
                state.update(status="BUSY", reason=reason, retryable=False, retry_after_ms=0)
            return state

    @contextmanager
    def reserve(self, name, deadline, cancel, *, wait=False, job_deadline=None):
        if job_deadline is None:
            job_deadline = deadline
        if not math.isfinite(deadline) or not math.isfinite(job_deadline) or job_deadline < deadline:
            raise ValueError("finite admission deadline required")
        start = self.clock()
        ticket, last = object(), None
        try:
            while True:
                with self.lock:
                    if cancel.is_set():
                        raise CancelledError()
                    left = deadline - self.clock()
                    if left <= 0:
                        if last is not None:
                            raise Busy(last)
                        raise TimeoutError("admission deadline")
                    bypass = []
                    state = self._view(name, ticket, bypass)
                    if cancel.is_set():
                        raise CancelledError()
                    left = deadline - self.clock()
                    if left <= 0:
                        if last is not None:
                            raise Busy(last)
                        raise TimeoutError("admission deadline")
                    if state["available_slots"]:
                        if self.waiters.pop(ticket, None) is not None:
                            self._notify()
                        for pending in bypass:
                            pending.skips += 1
                        self.holders[ticket] = name, job_deadline
                        self._recount()
                        self.peak = max(self.peak, self.active)
                        break
                    if last is None:
                        self.deferrals += 1
                    if not wait or not state["retryable"]:
                        raise Busy(state)
                    if last is None:
                        if len(self.waiters) >= 2 * self.workers:
                            raise Busy(dict(state, reason="wait_limit"))
                        self.waiters[ticket] = _Wait(name, deadline, cancel)
                    last = state
                    # Host pressure needs the ordinary cooldown. Only an
                    # active reservation or queue position can change locally.
                    local = state["reason"] != "pressure" and (self.active or state["reason"] == "turn")
                    changed = self.changed if local else None
                delay = min(left, state["retry_after_ms"] / 1000)
                if changed is None:
                    cancel.wait(delay)
                else:
                    self._park(changed, cancel, delay)
            if cancel.is_set():
                raise CancelledError()
            yield int((self.clock() - start) * 1e6)
        finally:
            with self.lock:
                waiting = self.waiters.pop(ticket, None)
                held = self.holders.pop(ticket, None)
                self._recount()
                if waiting is not None or held is not None:
                    self._notify()
