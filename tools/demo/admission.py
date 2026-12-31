"""Per-runner backpressure for the private Linux fleet. No host configuration changes."""
from concurrent.futures import CancelledError
from contextlib import contextmanager
from dataclasses import asdict, dataclass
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

    def observe(self, name, mib):
        if mib is not None:
            if type(mib) is not int or mib <= 0:
                raise ValueError("invalid observed memory")
            with self.lock:
                self.high[name] = max(self.high[name], mib)

    def _view(self, name):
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
        cost = max(self.memory[name], self.high[name]) + 64
        limits = {"pressure": 0 if self.paused else self.workers,
                  "workers": self.workers - self.active,
                  "budget": (self.budget - self.used) // cost,
                  "ram": (host.available_mib - 1350 - self.used) // cost,
                  "disk": (host.disk_free_mib - 1750 - self.used) // cost}
        slots = max(0, min(limits.values()))
        return dict(status="READY" if slots else "BUSY", retryable=not slots,
                    reason=None if slots else min(limits, key=limits.get),
                    retry_after_ms=0 if slots else 500, available_slots=slots, active=self.active,
                    budget_mib=self.budget, reserved_mib=self.used, next_mib=cost,
                    observed_peak_mib=self.high[name], template=name, host=asdict(host))

    def status(self, name):
        with self.lock:
            return self._view(name)

    @contextmanager
    def reserve(self, name, deadline, cancel, *, wait=False):
        start = self.clock()
        deferred = False
        while True:
            if cancel.is_set():
                raise CancelledError()
            with self.lock:
                state = self._view(name)
                left = deadline - self.clock()
                if left <= 0:
                    if deferred:
                        raise Busy(last_busy)
                    raise TimeoutError("admission deadline")
                if state["available_slots"]:
                    cost = state["next_mib"]
                    self.used += cost
                    self.active += 1
                    self.peak = max(self.peak, self.active)
                    break
                if not deferred:
                    self.deferrals += 1
                    deferred = True
                last_busy = state
            if not wait:
                raise Busy(state)
            cancel.wait(min(left, state["retry_after_ms"] / 1000))
        try:
            if cancel.is_set():
                raise CancelledError()
            yield int((self.clock() - start) * 1e6)
        finally:
            with self.lock:
                self.used -= cost
                self.active -= 1
