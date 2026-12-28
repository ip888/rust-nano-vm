#!/usr/bin/env python3
"""Compare fresh boots and warm forks of the prebuilt Python catalogue."""
import argparse
import json
from pathlib import Path
import signal
import time

from smoke import headroom, launch, oom_count, probe, require, run_private, sync_clock


def micros():
    return time.monotonic_ns() // 1000


def batch(api, app, memory, count, warm):
    print(f"cases={count} snapshot={warm}", flush=True)
    start = micros()
    snapshot = None
    if warm:
        seed, first = launch(api, app, memory)
        require(first["requests_served"] == 1, "dirty seed")
        snapshot = api(f"/vms/{seed}/snapshot", "POST")["id"]
        api(f"/vms/{seed}", "DELETE")
    boundary = micros()
    setup = boundary - start
    cases, ids, tokens = [], set(), set()
    for _ in range(count):
        if warm:
            vm = api(f"/snapshots/{snapshot}/fork", "POST")["vm"]["id"]
            identity = bytes(api(f"/vms/{vm}/files?path=/run/nanovm/fork_id")["content"]).strip()
            require(identity and identity not in ids, "missing or reused fork identity")
            ids.add(identity)
            sync_clock(api, vm)
        else:
            vm, first = launch(api, app, memory)
            require(first["requests_served"] == 1, "dirty cold guest")
        # Each case must see the single readiness request before its own mutations.
        for expected in (2, 3):
            data = probe(api, app, vm)
            require(data["requests_served"] == expected, "unexpected catalogue state")
            token = data["token"]
            require(token and token not in tokens, "missing or repeated token")
            tokens.add(token)
        api(f"/vms/{vm}", "DELETE")
        end = micros()
        cases.append(end - boundary)
        boundary = end
    if warm:
        api(f"/snapshots/{snapshot}", "DELETE")
    require(not api("/snapshots")["snapshots"] and not api("/vms")["vms"], "incomplete cleanup")
    return dict(setup_us=setup, cases_us=cases, cleanup_us=micros() - boundary)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    for name in ("kernel", "archive", "server", "worker", "jailer"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--snapshot-first", action="store_true",
                        help="reverse the starting order at every tested batch size")
    args = parser.parse_args()
    args.app = "python"
    memory = 384
    initial = oom_count()
    root = args.output.absolute()
    root.mkdir(mode=0o700)
    headroom(root, memory)
    evidence = dict(workload="Python catalogue, two HTTP requests per isolated case",
                    baseline="fresh KVM boot from the same prebuilt initramfs", trials=[])

    def measure(api, app, memory):
        for index, count in enumerate((1, 2, 4)):
            pair = {}
            # Keep the execution order in the log. Never skip a failed run.
            first = args.snapshot_first if index % 2 == 0 else not args.snapshot_first
            for warm in (first, not first):
                headroom(root, memory)
                require(oom_count() == initial, "host OOM event")
                pair["snapshot" if warm else "baseline"] = batch(api, app, memory, count, warm)
            evidence["trials"].append(dict(verified=True, **pair))
            print(json.dumps(pair), flush=True)

    run_private(args, memory, "initramfs", measure, initial)
    with (root / "trials.json").open("x") as output:
        json.dump(evidence, output, indent=2)


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    main()
