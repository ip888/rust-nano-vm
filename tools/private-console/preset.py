"""Single-use local controller for the verified x86-64 rc2 Rust sample."""
import hashlib
import json
import os
from pathlib import Path
import secrets
import select
import stat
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


class Trial:
    def __init__(self, source):
        self.source = source
        self.cancel = threading.Event()
        self.lock = threading.Lock()
        self.report = {"phase": "idle", "workers": [], "cleaned": False}
        self.thread = None

    def update(self, **fields):
        with self.lock:
            self.report.update(fields)

    def status(self):
        with self.lock:
            return dict(self.report)

    def start(self):
        # Requests are serialized by HTTPServer. Never grant a second admission.
        if self.thread is None and not self.cancel.is_set():
            self.update(phase="verifying")
            self.thread = threading.Thread(target=self.run)
            self.thread.start()

    def close(self):
        self.cancel.set()
        if self.thread:
            self.thread.join()

    def run(self):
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
                proc = subprocess.Popen(
                    ["/usr/bin/python3", "-IB", "local/session.py", "session"],
                    cwd=dest, env={"PATH": "/usr/bin:/bin", "HOME": tmp},
                    stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                    start_new_session=True, bufsize=0)
                try:
                    def step(command):
                        if self.cancel.is_set():
                            raise InterruptedError()
                        proc.stdin.write((command + "\n").encode())
                        while not select.select([proc.stdout], [], [], 0.1)[0]:
                            if self.cancel.is_set() or time.monotonic() - start > 120:
                                raise InterruptedError()
                        row = json.loads(proc.stdout.readline(4096))
                        require(row["event"] == command)
                        return row

                    self.update(phase="preparing")
                    require(step("prepare")["memory_mib"] == 192)
                    self.update(phase="capturing")
                    snap = step("snapshot")
                    self.update(phase="restoring", parent_us=duration(snap, "parent_ready_us"),
                                snapshot_us=duration(snap, "snapshot_us"))
                    ids, rows = set(), []
                    for _ in range(3):
                        worker, = step("scale")["results"]
                        identity = worker["fork_id"]
                        require(identity and identity not in ids and worker["counter"] == 1
                                and worker["fixture"] == "WarmSeed")
                        ids.add(identity)
                        rows.append(dict(instance=secrets.token_hex(5), counter=1, fixture="WarmSeed",
                                         **{key: duration(worker, key) for key in
                                            ("fork_api_us", "ready_us", "result_us")}))
                        self.update(workers=rows.copy())
                    inventory = step("status")
                    require((inventory["guests"], inventory["snapshots"], inventory["forks"]) == (0, 1, 3))
                    phase = "complete"
                except InterruptedError:
                    phase = "cancelled"
                finally:
                    self.update(phase="cleaning")
                    # EOF is the CLI's normal cancellation path, even during a step.
                    proc.stdin.close()
                    try:
                        output = proc.communicate(timeout=20)[0]
                        clean = (proc.returncode == 0 and
                                 json.loads(output.splitlines()[-1]) == {"event": "stop", "cleaned": True})
                    except subprocess.TimeoutExpired:
                        proc.terminate()
                        try:
                            proc.wait(timeout=20)
                        except subprocess.TimeoutExpired:
                            proc.kill()
                            proc.wait()
                    finally:
                        proc.stdout.close()
        except Exception:
            phase = "failed"
        self.update(phase=phase if clean else "blocked", cleaned=clean,
                    elapsed_us=int((time.monotonic() - start) * 1e6))
