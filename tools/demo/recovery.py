#!/usr/bin/env python3
"""Exercise one warm slot, guest tmpfs isolation and snapshot deletion on KVM."""
import argparse
from concurrent.futures import CancelledError
import json
from urllib.error import HTTPError
from urllib.parse import urlencode
from pathlib import Path
import signal
import time

from smoke import headroom, launch, oom_count, probe, require, run_private, sync_clock

FILE = "/tmp/catalogue-recovery"


def read(api, vm, path):
    return bytes(api(f"/vms/{vm}/files?path={path}")["content"])


def wait_file(api, vm, path, timeout, cancel=None):
    """Only a typed missing path is pending. Keep the original lease deadline."""
    deadline = time.monotonic() + timeout
    query = urlencode({"path": path, "probe_v1": "true"})
    while True:
        left = deadline - time.monotonic()
        if left <= 0:
            raise TimeoutError("guest file deadline")
        if cancel is not None and cancel.is_set():
            raise CancelledError()
        try:
            result = api(f"/vms/{vm}/files?{query}", timeout=left, deadline=deadline, cancel=cancel)
        except HTTPError as exc:
            if exc.code != 409:
                raise
            with exc:
                body = exc.read(4097)
            if len(body) > 4096:
                raise
            try:
                data = json.loads(body)
            except (UnicodeError, ValueError):
                raise exc from None
            detail = data.get("error") if isinstance(data, dict) else None
            if not isinstance(detail, dict) or detail.get("code") != "guest_file_pending_v1":
                raise
            delay = max(0, min(0.05, deadline - time.monotonic()))
            if cancel is None:
                time.sleep(delay)
            else:
                cancel.wait(delay)
        else:
            if time.monotonic() >= deadline:
                raise TimeoutError("late guest file response")
            if cancel is not None and cancel.is_set():
                raise CancelledError()
            content = result.get("content") if isinstance(result, dict) else None
            require(isinstance(content, list) and all(type(v) is int and 0 <= v <= 255 for v in content),
                    "invalid guest file response")
            return bytes(content)


def write(api, vm, value):
    result = api(f"/vms/{vm}/files", "POST", {
        "path": FILE, "content": list(value), "mode": 0o600,
    })
    require(result["bytes"] == len(value) and read(api, vm, FILE) == value,
            "guest write did not persist")


def wait_for(predicate, reason):
    deadline = time.monotonic() + 15
    while not predicate():
        require(time.monotonic() < deadline, reason)
        time.sleep(0.05)


def exercise(api, app, memory, root, ipc):
    def sockets():
        return {p.name for p in ipc.glob("vm-*.sock")}

    seed, first = launch(api, app, memory)
    write(api, seed, b"snapshot")
    snap = api(f"/vms/{seed}/snapshot", "POST")["id"]
    write(api, seed, b"after capture")
    api(f"/vms/{seed}", "DELETE")
    # Fleet transfers the snapshot to a dedicated worker without a VM.
    keepers = sockets()
    require(len(keepers) == 1 and f"vm-{seed}.sock" not in keepers, "missing snapshot keeper")
    require(not api("/vms")["vms"], "seed still visible")
    ids = set()
    warm = set()
    for index in (0, 1):
        vm = api(f"/snapshots/{snap}/fork", "POST")["vm"]["id"]
        if index:
            require(f"vm-{vm}.sock" in warm, "second request missed the warm slot")
            # Delete while the next refill may still be in flight.
            api(f"/snapshots/{snap}", "DELETE")
        sync_clock(api, vm)
        identity = read(api, vm, "/run/nanovm/fork_id").strip()
        require(identity and identity not in ids, "missing or reused fork ID")
        ids.add(identity)
        require(read(api, vm, FILE) == b"snapshot", "guest inherited another VM's write")
        write(api, vm, f"child-{index}".encode())
        row = probe(api, app, vm)
        require(row["requests_served"] == first["requests_served"] + 1, "counter drift")
        api(f"/vms/{vm}", "DELETE")
        if not index:
            # A worker socket and completed restore both precede publication.
            def published():
                candidates = sockets() - keepers
                if len(candidates) != 1:
                    return False
                worker = next(iter(candidates)).removeprefix("vm-").removesuffix(".sock")
                marker = f"warm slot published snapshot={snap} vm={worker}".encode()
                return any(line.endswith(marker) for line in (root / "server.log").read_bytes().splitlines())

            wait_for(published, "refill deadline")
            warm = sockets() - keepers
            require(len(warm) == 1, "unexpected worker count")
    wait_for(lambda: not sockets(), "workers survived snapshot and VM deletion")
    require(not api("/snapshots")["snapshots"] and not api("/vms")["vms"], "inventory leak")
    print("verified snapshot keeper, warm worker reuse, independent tmpfs and teardown")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    for name in ("kernel", "archive", "server", "worker", "jailer"):
        parser.add_argument("--" + name, type=Path, required=True)
    args = parser.parse_args()
    args.app = "python"
    args.warm_slot = True
    memory = 384
    initial = oom_count()
    root = args.output.absolute()
    root.mkdir(mode=0o700)
    headroom(root, memory * 2)
    run_private(args, memory, "initramfs",
                lambda api, app, size, ipc: exercise(api, app, size, root, ipc), initial, pass_ipc=True)


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    main()
