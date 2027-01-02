"""One supervisor per local app. The client never signals a PID from disk."""
import contextlib
from dataclasses import replace
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import select
import shutil
import signal
import socket
import stat
import struct
import tempfile
import threading
import time

from admission import Busy, Host
from binary import verify_app
from recovery import read
import session
from simple import failure, prepare, proof, validate
from smoke import digest, require, run_private
from static_image import file_bytes

STATE = Path(".nanovm")
APP = re.compile("[a-z][a-z0-9-]{0,31}")


def directory(path):
    path.mkdir(mode=0o700, exist_ok=True)
    info = path.lstat()
    require(stat.S_ISDIR(info.st_mode) and info.st_uid == os.getuid() and not info.st_mode & 0o077,
            "Unsafe session directory. Use the original private extraction")


@contextlib.contextmanager
def lock(path):
    fd = os.open(path, os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            yield None
        else:
            yield fd
    finally:
        os.close(fd)


def record(folder):
    try:
        return json.loads(file_bytes(folder/"state.json", 4096))
    except FileNotFoundError:
        return None


def save(folder, data):
    with tempfile.NamedTemporaryFile(dir=folder, delete=False) as out:
        out.write(json.dumps(data).encode())
        out.flush()
        os.fsync(out.fileno())
    os.replace(out.name, folder/"state.json")
    fd = os.open(folder, os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def marker(folder, sid):
    info = folder.lstat()
    return f"{info.st_dev}/{info.st_ino}/{folder.name}/{sid}".encode()


def contract(cfg):
    # Includes memory and readiness settings that are not part of the cpio.
    # Keep arguments out of the state file.
    return hashlib.sha256(json.dumps(cfg, sort_keys=True).encode()).hexdigest()


def controller_scope(pid):
    # Private fleet IDs use this process's PID in the high 32 bits.
    route = next(line[3:] for line in Path(f"/proc/{pid}/cgroup").read_text().splitlines()
                 if line.startswith("0::"))
    parent = Path("/sys/fs/cgroup")/route.lstrip("/")
    while parent.name == "nanovm-jailer-init":
        parent = parent.parent
    require(parent.resolve() == parent and parent.is_relative_to("/sys/fs/cgroup"),
            "Unexpected controller cgroup")
    info = parent.stat()
    return dict(pid=pid, parent=str(parent), inode=[info.st_dev, info.st_ino])


def reclaim_leaves(scope):
    """Never signal a process or recursively clear a cgroup."""
    if scope is None:
        return
    pid = scope["pid"]
    parent = Path(scope["parent"])
    require(type(pid) is int and 0 < pid < 1 << 22 and parent.resolve() == parent
            and parent.is_relative_to("/sys/fs/cgroup"), "Invalid controller scope")
    if not parent.exists():
        return
    info = parent.stat()
    require([info.st_dev, info.st_ino] == scope["inode"], "Controller cgroup changed")
    # Refuse to touch a namespace that a live controller might have reused.
    require(not Path(f"/proc/{pid}").exists(), "Controller still present. Retry status")
    for leaf in parent.iterdir():
        if not leaf.name.startswith("nanovm-vm-"):
            continue
        suffix = leaf.name.removeprefix("nanovm-vm-")
        if not re.fullmatch("[1-9][0-9]{0,19}", suffix) or int(suffix) >> 32 != pid:
            continue
        try:
            info = leaf.lstat()
            require(stat.S_ISDIR(info.st_mode) and info.st_uid == os.getuid(),
                    "Unexpected worker cgroup owner")
            require((leaf/"cgroup.procs").read_text() == "" and not Path(f"/proc/{pid}").exists(),
                    "Worker still present. Retry status")
            # cgroup v2 also rejects rmdir if a process joined during cleanup.
            leaf.rmdir()
        except FileNotFoundError:
            continue


def cleanup(folder, state):
    """Only reclaim the marked directory from this exact session."""
    if state is None:
        return
    sid = state["session"]
    require(re.fullmatch("[0-9a-f]{32}", sid), "Invalid session record")
    root = Path("/var/tmp")/("nvm-app-" + sid)
    if os.path.lexists(root):
        info = root.lstat()
        require(stat.S_ISDIR(info.st_mode) and info.st_uid == os.getuid()
                and not info.st_mode & 0o077 and [info.st_dev, info.st_ino] == state["inode"]
                and file_bytes(root/".owner", 128) == marker(folder, sid),
                "Session ownership mismatch. Refusing cleanup")
        scope = state.get("controller")
        if scope is not None:
            require(json.loads(file_bytes(root/".controller", 4096)) == scope,
                    "Controller ownership mismatch")
            reclaim_leaves(scope)
        shutil.rmtree(root)
    (folder/"state.json").unlink()
    (folder/"owner.sock").unlink(missing_ok=True)


def peers(exclude):
    held = 0
    for folder in STATE.iterdir():
        if folder == exclude or not APP.fullmatch(folder.name):
            continue
        directory(folder)
        state = record(folder)
        if state is not None:
            if isinstance(state, dict) and state.get("changing"):
                raise Busy(dict(reason="session", status="BUSY", retryable=True, retry_after_ms=500))
            cost = state.get("reserved") if isinstance(state, dict) else None
            require(type(cost) is int and 0 <= cost <= 65536, "Invalid session reservation")
            held += cost
    return held


def available(root, exclude=None):
    h = Host.read(root)
    other = peers(exclude)
    return replace(h, available_mib=h.available_mib-other, disk_free_mib=h.disk_free_mib-other)


@contextlib.contextmanager
def transient(args):
    """A one-shot also shares the package's admission transaction."""
    validate(args)
    directory(STATE)
    with lock(STATE) as transaction:
        require(transaction is not None, "Another local command is active. Try again")
        folder = STATE/args.name
        directory(folder)
        with lock(folder) as owner:
            require(owner is not None and record(folder) is None,
                    "This name is in use. Check app status or choose another name")
            yield


def peer(sock):
    _, uid, _ = struct.unpack("3i", sock.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
    require(uid == os.getuid(), "Wrong session owner")


def send(sock, data):
    sock.sendall(json.dumps(data).encode() + b"\n")


def receive(sock):
    with sock.makefile("rb") as stream:
        line = stream.readline(65537)
    require(line.endswith(b"\n") and len(line) <= 65536, "Supervisor unavailable. Run app status")
    return json.loads(line)


def inactive(name, stale=False):
    state = "interrupted" if stale else "stopped"
    return dict(event=state, app=name, requested=0, admitted=0, ready=0, pending=0, failed=int(stale),
                cleaned=not stale, message=f"{name} is {state}.")


class Resident:
    def __init__(self, s, folder, state):
        self.s, self.folder, self.state = s, folder, state
        self.live = []
        self.timing = {}

    def add(self):
        cancel = threading.Event()
        with contextlib.ExitStack() as stack:
            # The lifetime is explicit. Capacity is released only after DELETE.
            stack.enter_context(self.s.gate.reserve("local", time.monotonic()+45, cancel,
                                                    job_deadline=time.monotonic()+86400))
            def retain(vm, row):
                self.live.append((vm, proof(row), stack.pop_all()))
            self.s.worker(cancel, retain=retain)
            if self.s.gate.used > self.s.gate.budget:
                raise Busy(dict(status="BUSY", reason="budget", retryable=False,
                                budget_mib=self.s.gate.budget, reserved_mib=self.s.gate.used))

    def remove(self):
        vm, _, reservation = self.live[-1]
        self.s.api(f"/vms/{vm}", "DELETE")
        reservation.close()
        self.live.pop()

    def status(self):
        rows = self.s.api("/vms")["vms"]
        inventory = {row["id"] for row in rows if row["state"] == "running"}
        require(len(rows) == len(inventory), "Unexpected guest state. Stop this app")
        require(inventory == {vm for vm, _, _ in self.live}, "Guest inventory changed. Stop this app")
        results = []
        for vm, row, _ in self.live:
            identity = read(self.s.api, vm, "/run/nanovm/fork_id").strip().decode()
            require(identity == row["fork_id"], "Guest identity changed. Stop this app")
            if self.s.cfg["fork_ack"]:
                ack = read(self.s.api, vm, "/tmp/fork-ack").strip().decode()
                require(ack == identity, "Wrong live fork acknowledgment")
            if self.s.sample:
                verify_app(self.s.api, vm)
                output = json.loads(read(self.s.api, vm, "/tmp/out1"))
                require(output["count"] == 1 and output["seed"] == self.s.seed
                        and output["fixture"] == "WarmSeed", "Guest result changed")
            else:
                # Prove current readiness. A live PID can stop serving.
                row = proof(dict(row, ready=self.s.ready(self.s.api, vm)))
            results.append(row)
        count = len(results)
        name = self.folder.name
        return dict(event="running", app=name, session=self.state["session"],
                    requested=count, admitted=count, ready=count, failed=0, pending=0,
                    results=results, snapshots=1, forks=len(self.s.ids),
                    reserved_mib=self.s.gate.used, **self.timing,
                    message=f"{name} is running. {count} of {count} ready. Stop with ./nanovm app stop {name}")

    def persist(self):
        self.state.update(reserved=self.s.gate.used, count=len(self.live), changing=False)
        save(self.folder, self.state)

    def resize(self, conn, target, timeout):
        """Serialize changes, hold each real guest and roll back failed additions."""
        require(type(target) is int and (target in (1, 2) or 4 <= target <= 65536)
                and type(timeout) is int and 1 <= timeout <= 300, "Invalid scale request")
        end = time.monotonic() + timeout

        def check_client():
            if time.monotonic() >= end or select.select([conn], [], [], 0)[0]:
                raise TimeoutError("Scale cancelled")

        current = len(self.live)
        before = self.status()
        if current == target:
            return 0, before
        try:
            if target > 4:
                raise Busy(dict(reason="workers", status="BUSY", maximum=4, retryable=False))
            if target > current:
                state = self.s.gate.additional("local", target-current)
                if state["available_slots"] < target-current:
                    raise Busy(state)
                session.doctor(self.s.root, self.s.cfg["memory_mib"], target)
                # Publish a conservative claim even if the CLI disappears
                # and releases the package command lock during restore.
                def claim(cost):
                    self.state.update(changing=True, reserved=max(self.s.gate.used, target*cost))
                    save(self.folder, self.state)
                claim(state["next_mib"])
                while len(self.live) < target:
                    check_client()
                    try:
                        self.add()
                    finally:
                        # observe() may have raised every guest's cost, even
                        # when this worker failed. Keep peers out until persist.
                        claim(self.s.gate.status("local")["next_mib"])
                result = self.status()
                check_client()
            else:
                check_client()
                while len(self.live) > target:
                    self.remove()
                result = self.status()
            self.persist()
            return 0, result
        except Exception as exc:
            while len(self.live) > current:
                self.remove()
            code, info = failure(exc)
            # If DELETE or reconciliation fails, leave the conservative
            # claim in place until the controller and all workers exit.
            actual = self.status()
            require(self.s.gate.used <= self.s.gate.budget, "Observed guest memory exceeds budget")
            self.persist()
            info.update(app=actual["app"], session=actual["session"], requested=target,
                        admitted=actual["admitted"], ready=actual["ready"], pending=0,
                        failed=0 if code == 75 else max(0, target-actual["ready"]))
            info["message"] = (f"{target} requested, {actual['ready']} admitted and ready. "
                               + info["message"])
            return code, info

    def serve(self, first):
        self.s.events = lambda _, **kw: self.timing.update(kw)
        with self.s.reserve(threading.Event()):
            self.s.capture()
        with socket.socket(socket.AF_UNIX) as listener:
            listener.bind(str(self.folder/"owner.sock"))
            listener.listen(4)
            self.add()
            self.persist()
            send(first, (0, self.status()))
            first.close()
            check_at = time.monotonic() + 2
            while True:
                if time.monotonic() >= check_at:
                    host = Host.read(self.s.root)
                    require(host.oom_kills == self.s.initial and host.memory_full_avg10 <= 12
                            and host.available_mib >= 660 and host.swap_free_mib >= 2400
                            and host.disk_free_mib >= 1200, "Unsafe host pressure")
                    self.s.api("/vms", timeout=5)
                    check_at = time.monotonic() + 2
                listener.settimeout(max(0.01, check_at - time.monotonic()))
                try:
                    conn, _ = listener.accept()
                except TimeoutError:
                    continue
                try:
                    conn.settimeout(5)
                    peer(conn)
                    req = receive(conn)
                    if req == "stop":
                        return conn
                    resizing = isinstance(req, dict) and set(req) == {"instances", "timeout"}
                    try:
                        if resizing:
                            reply = self.resize(conn, req["instances"], req["timeout"])
                        else:
                            require(req == "status", "Unknown session command")
                            reply = (0, self.status())
                    except Exception as exc:
                        if resizing:
                            # An ordinary rejected resize already returned a reply.
                            # An exception here means inventory is no longer proven.
                            with conn, contextlib.suppress(OSError):
                                send(conn, (1, dict(event="error", app=self.folder.name,
                                    message="Scale could not be verified. Shutting down. Check app status.")))
                            return None
                        code, details = failure(exc)
                        details.update(app=self.folder.name, ready=0, failed=len(self.live),
                                       pending=0, admitted=len(self.live), requested=len(self.live))
                        reply = code, details
                    send(conn, reply)
                except (OSError, ValueError, RuntimeError):
                    pass
                conn.close()


def supervise(first, folder, owner_fd, args):
    """Only this process owns the API token and guest handles."""
    state = stop = None
    try:
        sid = secrets.token_hex(16)
        root = Path("/var/tmp")/("nvm-app-" + sid)
        root.mkdir(mode=0o700)
        (root/".owner").write_bytes(marker(folder, sid))
        info = root.stat()
        state = dict(session=sid, inode=[info.st_dev, info.st_ino], reserved=0, count=0, changing=True)
        save(folder, state)
        cfg, initial, gate, config = prepare(args, root, lambda: available(root, folder))
        config.owner_fds = (owner_fd,)
        state["image"] = digest(config.archive)
        state["contract"] = contract(cfg)

        def started(pid):
            scope = controller_scope(pid)
            (root/".controller").write_text(json.dumps(scope))
            state["controller"] = scope
            save(folder, state)
        config.on_start = started
        state["budget"] = args.budget_mib
        state["sample"] = args.name == "sample" or args.warm_seed

        def control(api, app, memory):
            nonlocal stop
            s = session.Session(api, cfg, state["sample"], root, initial, gate, private=True)
            resident = Resident(s, folder, state)
            try:
                stop = resident.serve(first)
            finally:
                while resident.live:
                    resident.remove()
        run_private(config, cfg["memory_mib"], "initramfs", control, initial)
        reply = 0, inactive(args.name)
    except (KeyboardInterrupt, Exception) as exc:
        reply = failure(exc)
    try:
        cleanup(folder, state)
    except Exception as exc:
        reply = failure(exc)
    os.close(owner_fd)
    if stop or first.fileno() != -1:
        send(stop or first, reply)


def reap(pid):
    deadline = time.monotonic() + 30
    while not os.waitpid(pid, os.WNOHANG)[0]:
        if time.monotonic() >= deadline:
            # Only the still-unreaped child. The controller loses its pipe.
            os.kill(pid, signal.SIGKILL)
            raise RuntimeError("Shutdown deadline exceeded. Run app status to reconcile")
        time.sleep(0.05)


def launch(folder, fd, transaction, args):
    client, first = socket.socketpair()
    pid = os.fork()
    if pid == 0:
        try:
            os.setsid()
            client.close()
            os.close(transaction)
            with open(os.devnull, "r+b") as dev:
                for n in range(3):
                    os.dup2(dev.fileno(), n)
            os.environ.clear()
            os.environ["PATH"] = os.defpath
            supervise(first, folder, fd, args)
        finally:
            os._exit(0)
    first.close()
    with client:
        client.settimeout(args.timeout)
        try:
            reply = receive(client)
        except BaseException:
            # This is our unreaped direct child, never a PID loaded from disk.
            os.kill(pid, signal.SIGTERM)
            reap(pid)
            raise
        if reply[0]:
            reap(pid)
        return reply


def talk(folder, request, timeout):
    with socket.socket(socket.AF_UNIX) as sock:
        sock.settimeout(timeout)
        sock.connect(str(folder/"owner.sock"))
        peer(sock)
        send(sock, request)
        return receive(sock)


def one(args, name, transaction, progress):
    folder = STATE/name
    directory(folder)
    with lock(folder) as fd:
        state = record(folder)
        if fd is not None:
            if state:
                cleanup(folder, state)
                if args.action == "status":
                    return 1, inactive(name, stale=True)
            if args.action == "run":
                progress("Preparing a private guest and checking its first result…")
                return launch(folder, fd, transaction, args)
            require(args.action != "scale", f"{name} is stopped. Run it before scaling")
            return 0, inactive(name)
        require(state, "App is starting or stopping. Try status again")
        if args.action == "run":
            with tempfile.TemporaryDirectory(dir="/var/tmp") as work:
                cfg = session.prepare(args, Path(work))
                require(not cfg.get("guest_port") or args.allow_loopback, "HTTP requires --allow-loopback")
                require(digest(Path(work)/"image/guest.cpio.gz") == state["image"]
                        and contract(cfg) == state.get("contract")
                        and args.budget_mib == state["budget"]
                        and (args.name == "sample" or args.warm_seed) == state["sample"],
                        "This name already has different inputs. Stop it or choose another name")
        if args.action == "scale":
            progress(f"Checking capacity and resizing {name} to {args.instances}…")
            return talk(folder, dict(instances=args.instances, timeout=args.timeout), args.timeout)
        return talk(folder, "stop" if args.action == "stop" else "status", args.timeout)


def command(args, progress):
    if args.name is not None:
        validate(args)
    directory(STATE)
    with lock(STATE) as fd:
        require(fd is not None, "Another local command is active. Try again")
        if args.name is not None:
            return one(args, args.name, fd, progress)
        rows = []
        code = 0
        for folder in sorted(STATE.iterdir()):
            if APP.fullmatch(folder.name):
                status, row = one(args, folder.name, fd, progress)
                if row["event"] != "stopped":
                    code = max(code, status)
                    rows.append(row)
        return code, dict(event="status", apps=rows,
                          message="\n".join(r["message"] for r in rows) or "No apps running.")
