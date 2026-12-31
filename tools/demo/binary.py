#!/usr/bin/env python3
"""Pack or locally verify a trusted Linux amd64 service or worker."""
import argparse
import json
import os
import signal
import time
from pathlib import Path
from urllib.error import HTTPError, URLError

from recovery import read
from smoke import digest, headroom, oom_count, require, run_private, sync_clock
from static_image import pack


def now():
    return time.monotonic_ns() // 1000


def memory_sample(pid):
    """Resident and proportional KiB for a process and its current children."""
    root = Path("/proc") / str(pid)
    totals = {"Rss": 0, "Pss": 0}
    try:
        for line in (root / "smaps_rollup").read_text().splitlines():
            key, _, value = line.partition(":")
            if key in totals:
                totals[key] += int(value.split()[0])
        for children in root.glob("task/*/children"):
            for child in children.read_text().split():
                for key, value in memory_sample(child).items():
                    totals[key] += value
    except (FileNotFoundError, ProcessLookupError):
        pass
    return totals


def wait(probe, timeout, error="guest readiness deadline. Inspect server.log"):
    start = now()
    while True:
        try:
            return probe()
        except (URLError, TimeoutError) as exc:
            if isinstance(exc, HTTPError) and exc.code in (401, 403):
                raise
            if now() - start >= timeout * 1_000_000:
                raise RuntimeError(error) from exc
            time.sleep(0.05)


def check_row(row, count, seed, nonces):
    require(row["fixture"] == "WarmSeed" and row["count"] == count and
            row["seed"] == seed and len(seed) == 32, "wrong fixture, seed or counter")
    nonce = row["nonce"]
    require(len(nonce) == 32 and nonce != seed and nonce not in nonces, "missing or repeated entropy")
    nonces.add(nonce)


def verify_app(api, vm):
    result = api(f"/vms/{vm}/exec", "POST", {
        "program": "/nanovm/busybox", "args": ["sh", "-ec",
            ('p=$(/nanovm/busybox cat /run/nanovm/app.pid); /nanovm/busybox kill -0 "$p"; '
            '/nanovm/busybox grep -Eq "^Uid:[[:space:]]+65534[[:space:]]+65534" /proc/"$p"/status')],
        "timeout_ms": 3000})
    require(result["exit_code"] == 0, "expected live unprivileged guest app")


def check_no_ack(api, vm):
    absent = api(f"/vms/{vm}/exec", "POST", {
        "program": "/nanovm/busybox", "args": ["sh", "-ec",
            "[ ! -e /tmp/fork-ack ] && [ ! -L /tmp/fork-ack ]"],
        "timeout_ms": 3000})
    require(absent["exit_code"] == 0, "remove stale fork acknowledgment before snapshot")


def exercise(api, cfg, args, count, warm, initial):
    """One sequential batch. Keep common setup and teardown in the totals."""
    memory = cfg["memory_mib"]
    port = cfg.get("guest_port")
    ids, nonces = set(), set()
    samples = []
    batch = {"setup_us": 0, "cases_us": []}
    snapshot = None
    seed = None

    def boot():
        ports = [{"guest_port": port}] if port else []
        vm = api("/vms", "POST", {"template": args.app, "memory_mib": memory,
                                   "port_forwards": ports})["id"]
        api(f"/vms/{vm}/start", "POST")
        sync_clock(api, vm)
        return vm

    def ready(vm):
        if port:
            return wait(lambda: api(f"/vms/{vm}/ports/{port}", raw_http=True), args.timeout)
        return wait(lambda: read(api, vm, "/tmp/" + cfg["ready_file"]), args.timeout)

    start = now()
    if warm:
        headroom(args.output, memory)
        require(oom_count() == initial, "new host OOM event")
        vm = boot()
        row = ready(vm)
        parent_ready = now() - start
        verify_app(api, vm)
        if args.demo:
            seed = json.loads(row)["seed"]
            check_row(json.loads(row), 0, seed, nonces)
        if cfg["fork_ack"]:
            check_no_ack(api, vm)
        before = now()
        snapshot = api(f"/vms/{vm}/snapshot", "POST")["id"]
        elapsed = now() - before
        api(f"/vms/{vm}", "DELETE")
        batch["setup_us"] = now() - start
        print(f"parent_ready_us={parent_ready} snapshot_request_us={elapsed}")
    for _ in range(count):
        boundary = now()
        headroom(args.output, memory)
        require(oom_count() == initial, "new host OOM event")
        case = now()
        sample = {}
        if warm:
            vm = api(f"/snapshots/{snapshot}/fork", "POST")["vm"]["id"]
            sample["fork_api_us"] = now() - case
            identity = read(api, vm, "/run/nanovm/fork_id").strip()
            require(identity and identity not in ids, "missing or reused fork identity")
            ids.add(identity)
            sync_clock(api, vm)
            if cfg["fork_ack"]:
                ack = wait(lambda vm=vm: read(api, vm, "/tmp/fork-ack"), args.timeout)
                require(ack.strip() == identity, "incorrect fork acknowledgment")
        else:
            vm = boot()
        row = ready(vm)
        sample["ready_us"] = now() - case
        verify_app(api, vm)
        if args.demo:
            result = json.loads(row)
            if not warm:
                seed = result["seed"]
            # The Rust readiness file is inherited. Test entropy on new outputs.
            if args.demo == "rust" and warm:
                require(result["seed"] == seed and result["count"] == 0, "wrong inherited state")
            else:
                check_row(result, 0, seed, nonces)
            for n in (1, 2):
                if args.demo == "go":
                    result = api(f"/vms/{vm}/ports/{port}/work")
                else:
                    api(f"/vms/{vm}/files", "POST", {
                        "path": f"/tmp/job{n}", "content": [1], "mode": 0o644})
                    result = json.loads(wait(lambda vm=vm, n=n: read(api, vm, f"/tmp/out{n}"), args.timeout))
                check_row(result, n, seed, nonces)
                if n == 1:
                    sample["first_result_us"] = now() - case
        sample["runner_tree_kib"] = memory_sample(os.getpid())
        before = now()
        api(f"/vms/{vm}", "DELETE")
        sample["delete_us"] = now() - before
        batch["cases_us"].append(now() - boundary)
        samples.append(sample)
    before = now()
    if warm:
        api(f"/snapshots/{snapshot}", "DELETE")
    require(not api("/vms")["vms"] and not api("/snapshots")["snapshots"], "inventory leak")
    batch["cleanup_us"] = now() - before
    print(json.dumps({"warm": warm, "samples": samples, "batch": batch}), flush=True)
    return batch


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("pack", "run"))
    parser.add_argument("manifest", type=Path)
    parser.add_argument("output", type=Path, help="fresh private directory")
    parser.add_argument("--busybox", type=Path, required=True)
    parser.add_argument("--agent", type=Path, required=True)
    parser.add_argument("--oci-layout", type=Path, help="trusted local OCI scratch profile")
    parser.add_argument("--oci-digest", help="required sha256:... image manifest digest")
    parser.add_argument("--runtime-dir", type=Path, help="opt into pinned Debian amd64 dynamic ELF libraries")
    parser.add_argument("--kernel", type=Path)
    parser.add_argument("--bin-dir", type=Path, default=Path("target/debug"))
    parser.add_argument("--forks", type=int, choices=range(1, 9), default=3)
    parser.add_argument("--timeout", type=int, choices=range(1, 61), default=15, metavar="SECONDS")
    parser.add_argument("--demo", choices=("go", "rust"), help="verify the bundled example protocol")
    parser.add_argument("--compare", action="store_true", help="pair batches of 1 and N with cold boots")
    args = parser.parse_args()
    if (args.oci_layout is None) != (args.oci_digest is None):
        parser.error("supply --oci-layout and --oci-digest together")
    if args.action == "pack" and args.demo:
        parser.error("use run to verify a demo")
    if args.action == "run" and not args.kernel:
        parser.error("run requires --kernel")
    if args.compare and (not args.demo or args.forks == 1 or args.action != "run"):
        parser.error("--compare requires run, --demo and at least two forks")
    if os.geteuid() == 0:
        parser.error("use an unprivileged Linux account")
    initial = oom_count()
    start = now()
    oci = (args.oci_layout, args.oci_digest) if args.oci_layout is not None else None
    cfg = pack(args.manifest, args.agent, args.busybox, args.output, args.runtime_dir, oci)
    if oci:
        print(f"verified local OCI linux/amd64 {args.oci_digest}")
    args.archive = args.output / "guest.cpio.gz"
    print(f"pack_us={now()-start} sha256={digest(args.archive)}", flush=True)
    if (args.oci_layout is None) != (args.oci_digest is None):
        parser.error("supply --oci-layout and --oci-digest together")
    if args.action == "pack":
        return
    require(not args.demo or (args.demo == "go") == ("guest_port" in cfg), "wrong demo protocol")
    args.app = "dynamic" if args.runtime_dir else "static"
    args.fork_clock = True
    args.server = args.bin_dir / "nanovm-control-plane"
    args.worker = args.bin_dir / "nanovm-vmm-child"
    args.jailer = args.bin_dir / "nanovm-jailer"
    headroom(args.output, cfg["memory_mib"])
    trials = []

    def run(api, app, memory):
        if not args.compare:
            exercise(api, cfg, args, args.forks, True, initial)
            return
        for count, order in [(1, (False, True)), (args.forks, (True, False))]:
            pair = {}
            for warm in order:
                pair["snapshot" if warm else "baseline"] = exercise(api, cfg, args, count, warm, initial)
            trials.append(dict(verified=True, **pair))

    run_private(args, cfg["memory_mib"], "initramfs", run, initial)
    if args.compare:
        with (args.output / "trials.json").open("x") as out:
            json.dump({"workload": args.demo + (" dynamic" if args.runtime_dir else " static") + " fixture, two operations",
                           "baseline": "fresh KVM boot from identical archive", "trials": trials}, out, indent=2)


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    main()
