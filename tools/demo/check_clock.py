#!/usr/bin/env python3
"""Verify aged-snapshot clock refresh before probing a restored catalogue."""
import argparse
from pathlib import Path
import signal
import time

from smoke import headroom, launch, oom_count, probe, require, run_private


def sample(api, vm):
    result = api(f"/vms/{vm}/exec", "POST", {
        "program": "/nanovm/busybox", "args": ["date", "+%s"], "timeout_ms": 3000,
    })
    require(result["exit_code"] == 0, "guest clock read failed")
    guest = int(result["stdout"].strip())
    host = int(time.time())
    print(f"vm={vm} guest={guest} host={host} offset_s={guest-host}", flush=True)
    require(abs(guest - host) <= 2, "guest wall clock drift")
    return guest


def exercise(api, app, memory):
    seed, first = launch(api, app, memory)
    initial = sample(api, seed)
    snap = api(f"/vms/{seed}/snapshot", "POST")["id"]
    api(f"/vms/{seed}", "DELETE")
    # Exceed the whole-second sampling tolerance. Never run the client
    # clock-setting helper on a child, even when the first sample fails.
    time.sleep(6)
    seen = set()
    for _ in range(2):
        vm = api(f"/snapshots/{snap}/fork", "POST")["vm"]["id"]
        require(sample(api, vm) - initial >= 4, "restored time did not advance")
        identity = bytes(api(f"/vms/{vm}/files?path=/run/nanovm/fork_id")["content"]).strip()
        require(identity and identity not in seen, "missing or duplicate fork ID")
        seen.add(identity)
        row = probe(api, app, vm)
        require(row["requests_served"] == first["requests_served"] + 1, "counter drift")
        api(f"/vms/{vm}", "DELETE")
    api(f"/snapshots/{snap}", "DELETE")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("app", choices=["python", "node"])
    for name in ("kernel", "archive", "server", "worker", "jailer"):
        parser.add_argument("--" + name, type=Path, required=True)
    args = parser.parse_args()
    args.fork_clock = True
    memory = 384 if args.app == "python" else 640
    initial = oom_count()
    root = args.output.absolute()
    root.mkdir(mode=0o700)
    headroom(root, memory)
    run_private(args, memory, "initramfs", exercise, initial)


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    main()
