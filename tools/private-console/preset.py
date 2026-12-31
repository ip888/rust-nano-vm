"""Single-use local controller for the verified x86-64 rc2 Rust sample."""
import hashlib
import json
import os
from pathlib import Path
import secrets
import select
import stat
import shutil
import subprocess
import tempfile
import threading
import time

# Hash of SHA256SUMS from the verified release archive, independent of user input.
MANIFEST = "0bafe5a9feaddf19155c36450343c42fb26b2c22a3b2833355b61c984ce2e6cf"
BUSYBOX = "7ae95c260622412ceba6eb9f45d68f616cdc091a1d71d6c0a08b5875bb2c31dd"
EXECUTABLES = {"nanovm", "nanovm-control-plane", "nanovm-vmm-child", "nanovm-jailer"}


def require(ok):
    if not ok:
        raise ValueError("preset validation failed")


def read(path, digest, limit):
    info = path.lstat()
    require(stat.S_ISREG(info.st_mode) and info.st_size <= limit)
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as f:
        require(os.path.samestat(info, os.fstat(fd)))
        data = f.read(limit + 1)
    require(len(data) == info.st_size and hashlib.sha256(data).hexdigest() == digest)
    return data


def stage(source, dest):
    # Only pinned files go into a fresh private tree, including Python imports.
    # Never launch a binary or import a Python module in the supplied directory.
    sums = read(source / "SHA256SUMS", MANIFEST, 8192).decode("ascii")
    for row in sums.splitlines() + [BUSYBOX + "  guest/busybox"]:
        digest, name = row.split("  ")
        if name not in EXECUTABLES and not name.startswith(("guest/", "sample/", "local/")):
            continue
        require(not Path(name).is_absolute() and ".." not in Path(name).parts)
        require(not (source / name).parent.is_symlink())
        data = read(source / name, digest, 64 << 20)
        target = dest / name
        target.parent.mkdir(exist_ok=True, mode=0o700)
        with target.open("xb") as f:
            f.write(data)
        target.chmod(0o500 if name in EXECUTABLES else 0o400)


def duration(row, key):
    value = row[key]
    require(type(value) is int and 0 <= value <= 120_000_000)
    return value


class CapacityError(Exception):
    @property
    def reason(self):
        return str(self) if str(self) in ("ram", "swap", "pressure", "disk") else "unknown"


def capacity():
    info = Path("/proc/meminfo").read_text().splitlines()
    available = next(int(line.split()[1]) for line in info if line.startswith("MemAvailable:"))
    psi = Path("/proc/pressure/memory").read_text().split("full avg10=")[1].split()[0]
    swap = next(int(line.split()[1]) for line in info if line.startswith("SwapFree:"))
    disk = shutil.disk_usage("/var/tmp").free // 1024**2
    # All presets use the same single 192 MiB worker sequentially.
    # Protect the host floor after accounting for RAM and worker overhead.
    reservation = 192 + 64
    if available < (1350 + reservation) * 1024:
        raise CapacityError("ram")
    if swap < 4096 * 1024:
        raise CapacityError("swap")
    if not 0 <= float(psi) < 1.0:
        raise CapacityError("pressure")
    if disk < 1750 + reservation:
        raise CapacityError("disk")
    return dict(available_mib=available // 1024, disk_mib=disk, full_avg10=float(psi))


def launch(dest, unit):
    # The engine starts a separate session. Bound the whole service cgroup,
    # even if this supervisor dies or the CLI exits without reaping its tree.
    return subprocess.Popen(
        ["/usr/bin/systemd-run", "--user", "--quiet", "--wait", "--collect", "--pipe",
         "--service-type=exec", "--unit=" + unit, "--working-directory=" + str(dest),
         "-p", "RuntimeMaxSec=140", "-p", "TimeoutStopSec=5", "-p", "KillMode=control-group",
         "/usr/bin/env", "-i", "PATH=/usr/bin:/bin", "HOME=" + str(dest),
         "/usr/bin/python3", "-IB", "local/session.py", "session"],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        start_new_session=True, bufsize=0)


def finish(proc, unit, timeout=20):
    try:
        # communicate owns EOF and drains output from any step in progress.
        output = proc.communicate(timeout=timeout)[0]
        stop = json.loads(output.splitlines()[-1])
        return (proc.returncode == 0 and stop == {"event": "stop", "cleaned": True}
                and stop["cleaned"] is True)
    except Exception:
        try:
            subprocess.run(["/usr/bin/systemctl", "--user", "stop", unit], timeout=10,
                           stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        finally:
            if proc.poll() is None:
                proc.kill()
            proc.wait()
        return False
    finally:
        proc.stdin.close()
        proc.stdout.close()


def marker():
    return Path("/var/tmp") / f"nanovm-private-{os.getuid()}.pending"


# Stable across invocations for one pinned preset. Instance IDs remain per run.
JOBS = tuple(f"rust-{MANIFEST[:12]}-{n}" for n in range(1, 4))


class Trial:
    def __init__(self, source):
        self.source = source
        self.jobs = JOBS
        self.cancel = threading.Event()
        self.lock = threading.Lock()
        self.permit = threading.Event()
        self.report = {"phase": "idle", "workers": [], "cleaned": False}
        self.thread = None

    def update(self, **fields):
        with self.lock:
            self.report.update(fields)

    def status(self):
        with self.lock:
            return dict(self.report)

    def start(self, count=3):
        # Requests are serialized by HTTPServer. Never grant a second admission.
        if self.thread is None and not self.cancel.is_set():
            require(type(count) is int and count in (1, 2, 3))
            self.jobs = JOBS[:count]
            self.update(phase="verifying", selected=count)
            self.thread = threading.Thread(target=self.run)
            self.thread.start()

    def close(self):
        self.cancel.set()
        if self.thread:
            self.thread.join()

    def run(self, *, batch=False):
        start = time.monotonic()
        clean = False
        phase = "failed"
        try:
            with tempfile.TemporaryDirectory(prefix="preset-", dir="/var/tmp") as tmp:
                dest = Path(tmp)
                stage(self.source, dest)
                if self.cancel.is_set():
                    self.update(phase="cancelled", cleaned=True)
                    return
                capacity()
                unit = "nanovm-preset-" + secrets.token_hex(16) + ".service"
                # Refuse a new trial after an unconfirmed stop, even on restart.
                with marker().open("x") as pending:
                    pending.write(unit + "\n")
                proc = launch(dest, unit)
                try:
                    def step(command):
                        if self.cancel.is_set():
                            raise InterruptedError()
                        proc.stdin.write((command + "\n").encode())
                        line = bytearray()
                        while not line.endswith(b"\n"):
                            if self.cancel.is_set() or time.monotonic() - start > 120:
                                raise InterruptedError()
                            if select.select([proc.stdout], [], [], 0.1)[0]:
                                byte = proc.stdout.read(1)
                                require(byte and len(line) < 4096)
                                line.extend(byte)
                        row = json.loads(line)
                        require(row["event"] == command)
                        return row

                    self.update(phase="preparing")
                    require(step("prepare")["memory_mib"] == 192)
                    self.update(phase="capturing")
                    snap = step("snapshot")
                    self.update(phase="restoring", parent_us=duration(snap, "parent_ready_us"),
                                snapshot_us=duration(snap, "snapshot_us"))
                    ids, rows = set(), []
                    for index, job in enumerate(self.jobs):
                        if index and not batch:
                            self.update(phase="waiting")
                            while not self.permit.wait(0.1):
                                if self.cancel.is_set() or time.monotonic() - start > 120:
                                    raise InterruptedError()
                            self.permit.clear()
                        if self.cancel.is_set() or time.monotonic() - start > 120:
                            raise InterruptedError()
                        capacity()
                        self.update(phase="restoring")
                        worker, = step("scale")["results"]
                        identity = worker["fork_id"]
                        require(isinstance(identity, str) and identity and identity not in ids
                                and type(worker["counter"]) is int and worker["counter"] == 1
                                and worker["fixture"] == "WarmSeed")
                        ids.add(identity)
                        rows.append(dict(job=job, instance=secrets.token_hex(5), counter=1, fixture="WarmSeed",
                                         **{key: duration(worker, key) for key in
                                            ("fork_api_us", "ready_us", "result_us")}))
                        self.update(workers=rows.copy())
                    inventory = step("status")
                    counts = (inventory["guests"], inventory["snapshots"], inventory["forks"])
                    require(all(type(n) is int for n in counts) and counts == (0, 1, len(self.jobs)))
                    phase = "complete"
                except InterruptedError:
                    phase = "cancelled"
                except CapacityError as error:
                    self.update(refusal=error.reason)
                    phase = "capacity"
                except Exception:
                    phase = "failed"
                finally:
                    self.update(phase="cleaning")
                    clean = finish(proc, unit)
        except CapacityError as error:
            self.update(phase="capacity", refusal=error.reason, cleaned=True)
            return
        except Exception:
            clean = False
            phase = "failed"
        if clean:
            try:
                marker().unlink()
            except OSError:
                clean = False
        self.update(phase=phase if clean else "blocked", cleaned=clean,
                    elapsed_us=int((time.monotonic() - start) * 1e6))
