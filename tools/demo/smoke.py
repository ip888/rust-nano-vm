#!/usr/bin/env python3
"""Authenticated, local-only KVM acceptance for the catalogue templates."""
import argparse
import errno
import selectors
from concurrent.futures import CancelledError
from io import BytesIO
import threading
from contextlib import contextmanager
from functools import partial
import hashlib
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import secrets
import shutil
import signal
import socket
import subprocess
import tempfile
import time
from urllib.error import HTTPError, URLError
from urllib.request import build_opener, HTTPHandler, HTTPRedirectHandler, ProxyHandler, Request


class UnixHTTP(HTTPHandler):
    """Carry the existing authenticated API over a package-private socket."""

    def __init__(self, path):
        super().__init__()
        self.path = os.fspath(path)

    def http_open(self, request):
        return self.do_open(partial(UnixConnection, unix_path=self.path), request)


class UnixConnection(HTTPConnection):
    def __init__(self, *args, unix_path, **kwargs):
        super().__init__(*args, **kwargs)
        self.path = unix_path

    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.settimeout(self.timeout)
        try:
            self.sock.connect(self.path)
        except BaseException:
            self.close()
            raise


def connect_probe(conn, deadline, check):
    """Only local numeric IPv4 or Unix endpoints. Never block on DNS or a full backlog."""
    unix = isinstance(conn, UnixConnection)
    if not unix:
        require(conn.host == "127.0.0.1", "expected a loopback probe")
    address = conn.path if unix else (conn.host, conn.port)
    sock = conn.sock = socket.socket(socket.AF_UNIX if unix else socket.AF_INET)
    sock.setblocking(False)
    check()
    error = sock.connect_ex(address)
    if error in (errno.EINPROGRESS, errno.EINTR, errno.EALREADY):
        with selectors.DefaultSelector() as selector:
            selector.register(sock, selectors.EVENT_WRITE)
            while True:
                check()
                if selector.select(max(0, min(.025, deadline - time.monotonic()))):
                    error = sock.getsockopt(socket.SOL_SOCKET, socket.SO_ERROR)
                    break
    # Linux Unix sockets return EAGAIN immediately on a full queue. No
    # request was sent and there is no pending connection to wait for.
    if error:
        raise OSError(error, os.strerror(error))
    check()
    sock.settimeout(max(.001, deadline - time.monotonic()))


def file_response(conn, request, deadline, cancel):
    """Bound the entire local probe, including trickling headers and error bodies."""
    def check():
        if cancel is not None and cancel.is_set():
            raise CancelledError()
        if time.monotonic() >= deadline:
            raise TimeoutError("guest file deadline")

    done = threading.Event()

    def interrupt(sock):
        while not done.wait(max(0, min(.025, deadline - time.monotonic()))):
            if time.monotonic() >= deadline or (cancel is not None and cancel.is_set()):
                try:
                    sock.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass  # Peer already closed.
                return

    try:
        check()
        if conn.sock is None:
            connect_probe(conn, deadline, check)
        # HTTPConnection may detach its socket as soon as the headers arrive.
        with conn.sock.dup() as handle:
            watchdog = threading.Thread(target=interrupt, args=(handle,))
            watchdog.start()
            try:
                check()
                conn.request("GET", request.selector, headers=dict(request.header_items()))
                with conn.getresponse() as response:
                    limit = 4 * 1024 * 1024 if response.status == 200 else 4096
                    raw = response.read(limit + 1)
                    check()
                    require(len(raw) <= limit, "oversized guest file response")
                    require(not response.length, "truncated guest file response")
                    if response.status != 200:
                        raise HTTPError(request.full_url, response.status, response.reason,
                                        response.headers, BytesIO(raw))
                    return json.loads(raw)
            finally:
                done.set()
                watchdog.join()
    finally:
        conn.close()
        check()


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def digest(path):
    with path.open("rb") as src:
        return hashlib.file_digest(src, "sha256").hexdigest()


def headroom(directory, memory):
    info = dict(line.split()[:2] for line in Path("/proc/meminfo").read_text().splitlines())
    available = int(info["MemAvailable:"]) // 1024
    disk = shutil.disk_usage(directory).free // 2**20
    print(f"available RAM={available} MiB disk={disk} MiB", flush=True)
    require(available >= memory + 768 and disk >= memory + 768, "insufficient headroom")
    pressure = Path("/proc/pressure/memory").read_text().splitlines()
    full = next(line for line in pressure if line.startswith("full "))
    require(float(full.split()[1].split("=")[1]) < 5, "host memory pressure")


def oom_count():
    for line in Path("/proc/vmstat").read_text().splitlines():
        if line.startswith("oom_kill "):
            return int(line.split()[1])
    raise RuntimeError("missing OOM counter")


def sync_clock(api, vm_id):
    deadline = time.monotonic() + 20
    while True:
        try:
            result = api(f"/vms/{vm_id}/exec", "POST", {
                "program": "/nanovm/clock", "args": [str(int(time.time()))],
                "timeout_ms": 3000})
        except HTTPError as error:
            if error.code < 500 or time.monotonic() >= deadline:
                raise
            time.sleep(0.25)
            continue
        require(result["exit_code"] == 0, "guest clock failed: " + result["stderr"])
        if abs(int(result["stdout"]) - int(time.time())) <= 2:
            return
        require(time.monotonic() < deadline, "guest clock deadline")


def probe(api, app, vm_id):
    data = api(f"/vms/{vm_id}/ports/8080")
    require(data["app"] == app and data["cheapest"] == "product-0"
            and data["rows_in_memory"] == 300000, "invalid catalogue")
    print(f'vm={vm_id} HTTP 200 requests={data["requests_served"]}', flush=True)
    return data


def launch(api, app, memory):
    vm = api("/vms", "POST", {"template": app, "memory_mib": memory,
                             "port_forwards": [{"guest_port": 8080}]})
    golden = vm["id"]
    api(f"/vms/{golden}/start", "POST")

    # Establish the vsock session before taking the time sample. The first
    # call can spend seconds waiting for the kernel and agent to boot.
    ready = api(f"/vms/{golden}/exec", "POST", {
        "program": "/nanovm/busybox", "args": ["true"], "timeout_ms": 3000})
    require(ready["exit_code"] == 0, "guest agent unavailable")
    sync_clock(api, golden)

    deadline = time.monotonic() + 45
    while True:
        try:
            return golden, probe(api, app, golden)
        except (HTTPError, URLError, TimeoutError) as exc:
            if isinstance(exc, HTTPError) and exc.code < 500:
                raise
            if time.monotonic() >= deadline:
                raise RuntimeError("golden readiness deadline") from exc
            time.sleep(0.25)


def exercise(api, app, memory):
    golden, _ = launch(api, app, memory)

    def inspect(vm_id):
        result = api(f"/vms/{vm_id}/exec", "POST", {
            "program": "/nanovm/busybox", "args": ["sh", "-ec",
                'pid=$(/nanovm/busybox cat /run/nanovm/app.pid); kill -0 "$pid"; '
                '/nanovm/busybox grep -Eq "^Uid:[[:space:]]+65534[[:space:]]+65534[[:space:]]" /proc/"$pid"/status; '
                'echo "$pid"; /nanovm/busybox date +%s; /nanovm/busybox cat /proc/uptime'],
            "timeout_ms": 3000})
        require(result["exit_code"] == 0, "guest app process missing")
        pid, epoch, uptime, _ = result["stdout"].split()
        print(f"vm={vm_id} pid={pid} uid=65534 guest_epoch={epoch} host_epoch={int(time.time())} uptime={uptime}")
        require(abs(int(epoch) - int(time.time())) <= 2, "guest wall clock drift")
        return pid, float(uptime)

    pid, uptime = inspect(golden)
    seed = probe(api, app, golden)["requests_served"]
    snap = api(f"/vms/{golden}/snapshot", "POST")["id"]
    ids, tokens = set(), set()
    expected = {golden: seed + 1}
    for count in (1, 2):
        fork = api(f"/snapshots/{snap}/fork", "POST")["vm"]["id"]
        require(fork not in expected, "reused VM id")
        identity = bytes(api(f"/vms/{fork}/files?path=/run/nanovm/fork_id")["content"]).strip()
        require(identity and identity not in ids, "missing or reused fork id")
        ids.add(identity)
        sync_clock(api, fork)
        for i in range(count):
            response = probe(api, app, fork)
            require(response["requests_served"] == seed + i + 1, "snapshot state mismatch")
            require(response["token"] and response["token"] not in tokens, "reused token")
            tokens.add(response["token"])
        child_pid, now = inspect(fork)
        require(child_pid == pid and now >= uptime, "process or monotonic clock regressed")
        expected[fork] = seed + count + 1
    visible = [row["id"] for row in api("/vms")["vms"]]
    require(sorted(visible) == sorted(expected), "fleet listing lost instance identity")
    for vm_id, value in expected.items():
        require(probe(api, app, vm_id)["requests_served"] == value, "copies share mutable state")
    print("two distinct fork IDs, inherited state and independent mutations verified")


def kill_private_group(server):
    try:
        os.killpg(server.pid, signal.SIGKILL)
    except ProcessLookupError:
        return False
    return True


def shutdown(server, grace=15):
    # The server starts its own session. Only its private group belongs
    # to this run, including workers that might be stuck during teardown.
    if server.poll() is None:
        server.terminate()
    try:
        code = server.wait(timeout=grace)
    except subprocess.TimeoutExpired as exc:
        kill_private_group(server)
        server.wait(timeout=5)
        raise RuntimeError("server shutdown deadline exceeded") from exc
    # Even a successful session leader can leave a running worker behind.
    leftovers = kill_private_group(server)
    require(code == 0, "server failed, inspect server.log")
    require(not leftovers, "server left workers running after shutdown")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("app", choices=["python", "node"])
    parser.add_argument("--kernel", type=Path, required=True)
    parser.add_argument("--archive", type=Path, required=True)
    for name, default in (("server", "control-plane"), ("jailer", "jailer"), ("worker", "vmm-child")):
        parser.add_argument("--" + name, type=Path, default=Path("target/release/nanovm-" + default))
    args = parser.parse_args()
    root = args.output.absolute()
    root.mkdir(mode=0o700)
    memory = 384 if args.app == "python" else 640
    initial_oom = oom_count()
    headroom(root, memory)
    run_private(args, memory, "initramfs", exercise, initial_oom)


@contextmanager
def ipc_directory(root):
    # Linux sockaddr_un.sun_path includes a trailing NUL. Reserve a full
    # decimal u64 VM ID, and count filesystem bytes, not characters.
    path = root / "ipc"
    if len(os.fsencode(path / "vm-18446744073709551615.sock")) < 108:
        yield path
    else:
        with tempfile.TemporaryDirectory(prefix="nvm-ipc-", dir="/var/tmp") as short:
            yield Path(short)


def run_private(args, memory, kind, exercise, initial_oom, *, external=None, templates=None, pass_ipc=False):
    """Use the caller's private, newly created run directory."""
    root = args.output.absolute()
    with ipc_directory(root) as ipc:
        if pass_ipc:
            exercise = partial(exercise, ipc=ipc)
        _run_private(args, memory, kind, exercise, initial_oom, external, templates, root, ipc)


def _run_private(args, memory, kind, exercise, initial_oom, external, templates, root, ipc):
    registry = root / "templates.json"
    cmdline = "console=ttyS0,115200 panic=1 rdinit=/init"
    if getattr(args, "fork_clock", False):
        cmdline += " NANOVM_AGENT_FORK_CLOCK=1"
    if templates is None:
        templates = {args.app: (args.kernel, args.archive)}
    registry.write_text(json.dumps({"version": 2, "templates": [{
        "name": name, "visibility": "public", "rootfs_kind": kind,
        "kernel": str(kernel.resolve()), "kernel_sha256": digest(kernel),
        "rootfs": str(archive.resolve()), "rootfs_sha256": digest(archive),
        "cmdline": cmdline
    } for name, (kernel, archive) in templates.items()]}, indent=2))
    private = getattr(args, "private_socket", False)
    if private:
        require(external is None, "private sessions have no network endpoint")
        addr = "localhost"  # HTTP Host only. UnixHTTP never resolves it.
    else:
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            addr = "127.0.0.1:" + str(sock.getsockname()[1])
    token = secrets.token_hex(24)
    env = dict(PATH=os.defpath, NANOVM_CONTROL_PLANE_ADDR=addr,
               NANOVM_BACKEND="fleet", NANOVM_API_TOKENS="local:" + token + "@admin",
               NANOVM_FLEET_JAILER_BINARY=str(args.jailer.resolve(strict=True)),
               NANOVM_FLEET_VMM_CHILD_BINARY=str(args.worker.resolve(strict=True)),
               NANOVM_FLEET_SOCKET_DIR=str(ipc),
               NANOVM_FLEET_SNAPSHOT_ROOT=str(root / "snapshots"),
               NANOVM_TEMPLATES_PATH=str(registry), NANOVM_TEMPLATE_IMAGE_VERIFY="1",
               NANOVM_TIMING="1", NANOVM_SERIAL_STDERR="1")
    if getattr(args, "warm_slot", False):
        env["NANOVM_WARM_POOL_PER_SNAPSHOT"] = "1"
        env["RUST_LOG"] = "info,control_plane::warm_pool=debug"
    if private:
        del env["NANOVM_CONTROL_PLANE_ADDR"]
        env["NANOVM_PRIVATE_SOCKET"] = str(root / "control.sock")
        env.pop("NANOVM_SERIAL_STDERR")
        opener = build_opener(ProxyHandler({}), NoRedirect(), UnixHTTP(root / "control.sock"))
    else:
        opener = build_opener(ProxyHandler({}), NoRedirect())
    start = time.monotonic()
    log = root / "server.log"

    def api(path, method="GET", body=None, *, raw_http=False, timeout=25,
            deadline=None, cancel=None):
        headers = {"Authorization": "Bearer " + token, "Content-Type": "application/json"}
        data = json.dumps(body).encode() if body is not None and not isinstance(body, bytes) else None
        if isinstance(body, bytes):
            headers["Content-Type"] = "application/x-www-form-urlencoded"
            data = body
        request = Request("http://" + addr + "/v1" + path, data, headers, method=method)
        if deadline is not None:
            require(method == "GET" and body is None and "/files?" in path, "invalid file probe")
            conn = (UnixConnection(addr, timeout=timeout, unix_path=str(root / "control.sock"))
                    if private else HTTPConnection(addr, timeout=timeout))
            return file_response(conn, request, deadline, cancel)
        with opener.open(request, timeout=timeout) as response:
            print(f"{time.monotonic()-start:.3f}s {method} {path} {response.status}", flush=True)
            if "/ports/" in path:
                require(response.status == 200, "expected HTTP 200")
            if raw_http and private:
                raw = response.read(4097)
                require(len(raw) <= 4096, "readiness response exceeds 4096 bytes")
            else:
                raw = response.read()
            if raw_http:
                return raw
            return json.loads(raw) if raw else None

    with log.open("xb") as output:
        server = subprocess.Popen([args.server], env=env, stdout=output,
                                  stdin=subprocess.PIPE if private else None,
                                  pass_fds=getattr(args, "owner_fds", ()),
                                  stderr=output, start_new_session=True)
        try:
            if private and getattr(args, "on_start", None):
                args.on_start(server.pid)
            while b"nanovm-control-plane listening" not in log.read_bytes():
                require(server.poll() is None and time.monotonic() - start < 10, "server startup failed")
                time.sleep(0.05)
            try:
                if external is None:
                    exercise(api, args.app, memory)
                else:
                    external(api, addr, token)
            finally:
                # Only this freshly started private server belongs to the trial.
                for kind in ("snapshots", "vms"):
                    for item in api("/" + kind)[kind]:
                        api(f"/{kind}/{item['id']}", "DELETE")
                    require(not api("/" + kind)[kind], "cleanup failed for " + kind)
        finally:
            try:
                shutdown(server)
            finally:
                if private:
                    server.stdin.close()
    for folder in (ipc, root / "snapshots"):
        require(not list(folder.glob("*")), f"remaining files in {folder}")
    require(oom_count() == initial_oom, "host OOM during trial")
    print(f"PASS {args.app} with cleanup in {time.monotonic()-start:.3f}s")


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    main()
