"""Private client of tools/java-demo/measure.py --api-server."""
import argparse
from functools import partial
import json
from pathlib import Path
import signal
import time
from urllib.error import HTTPError, URLError
from urllib.parse import urlencode

from smoke import oom_count, require, run_private


def full_pressure():
    lines = Path("/proc/pressure/memory").read_text().splitlines()
    full = next(line for line in lines if line.startswith("full "))
    return float(full.split()[1].split("=")[1])


def pace():
    start = time.monotonic()
    while full_pressure() >= 1:
        require(time.monotonic() - start < 60, "host pressure did not settle before fork")
        time.sleep(1)
    elapsed = time.monotonic() - start
    require(elapsed < 60, "host pressure did not settle before fork")
    print(f"pre_fork_wait_s={elapsed:.6f}", flush=True)


def exercise(api, app, memory, *, pace_forks=False):
    def measured_post(path):
        start = time.monotonic_ns()
        result = api(path, "POST", timeout=90)
        print(f"POST {path} elapsed_us={(time.monotonic_ns() - start) // 1000}", flush=True)
        return result

    golden = api("/vms", "POST", {"template": app, "memory_mib": memory,
                                  "port_forwards": [{"guest_port": p} for p in (8080, 8081)]})["id"]
    api(f"/vms/{golden}/start", "POST")

    def clock(vm, deadline=None):
        # The guest has no reliable RTC. Only adjust this private guest.
        def busybox(args):
            while True:
                remaining = 25 if deadline is None else deadline - time.monotonic()
                require(remaining > 0, "guest clock deadline exceeded")
                try:
                    result = api(f"/vms/{vm}/exec", "POST", {
                        "program": "/bin/busybox", "args": args() if callable(args) else args, "timeout_ms": 3000},
                        timeout=min(25, remaining))
                    break
                except (HTTPError, URLError, TimeoutError) as exc:
                    if isinstance(exc, HTTPError):
                        exc.close()
                        if exc.code < 500:
                            raise
                    if deadline is None:
                        raise
                    remaining = deadline - time.monotonic()
                    require(remaining > 0, "guest clock deadline exceeded")
                    time.sleep(min(0.4, remaining))
            require(result["exit_code"] == 0, "guest clock command failed")
            return int(result["stdout"].strip())
        before = busybox(["date", "+%s"])
        if abs(before - int(time.time())) > 2:
            busybox(lambda: ["date", "-u", "-s", f"@{int(time.time())}", "+%s"])
        after = busybox(["date", "+%s"])
        print(f"vm={vm} guest_before={before} guest_after={after} host={int(time.time())}")
        require(abs(after - int(time.time())) <= 2, "guest clock drift")

    def probe(vm, suffix, budget):
        deadline = time.monotonic() + budget
        while True:
            try:
                body = api(f"/vms/{vm}/ports/{suffix}", raw_http=True,
                           timeout=max(0.1, min(20, deadline - time.monotonic())))
                require(time.monotonic() <= deadline, "HTTP deadline exceeded")
                return body
            except (HTTPError, URLError, TimeoutError) as exc:
                if isinstance(exc, HTTPError) and exc.code < 500 and exc.code != 404:
                    raise
                if time.monotonic() >= deadline:
                    raise RuntimeError("readiness deadline exceeded") from exc
                time.sleep(0.4)

    def ready(vm, budget):
        require(probe(vm, "8081/nanovm-ready", budget).strip() == b"ready", "warmup marker")
        require(b"petclinic" in probe(vm, "8080", 20).lower(), "unexpected home page")

    def check(vm, city):
        # Retry only idempotent reads when the control-plane proxy failed
        # to send the request. Never replay edits or retry a bad H2 result.
        for attempt in range(3):
            try:
                body = api(f"/vms/{vm}/ports/8080/owners/1", raw_http=True, timeout=6)
                break
            except HTTPError as exc:
                try:
                    if exc.code != 500 or attempt == 2:
                        raise
                    try:
                        envelope = json.loads(exc.read(4096))
                    except (ValueError, RecursionError):
                        raise exc from None
                    error = envelope.get("error") if isinstance(envelope, dict) else None
                    if not (isinstance(error, dict) and error.get("code") == "internal"
                            and isinstance(error.get("message"), str)
                            and error["message"].startswith("guest HTTP proxy: ")):
                        raise
                finally:
                    exc.close()
                print(f"vm={vm} owner GET proxy HTTP 500, retry {attempt + 1}/2", flush=True)
                time.sleep(0.4)
        require(b"George Franklin" in body and f">{city}<".encode() in body, "unexpected H2 row")
        print(f"vm={vm} H2 city={city}")

    def edit(vm, city):
        data = urlencode(dict(firstName="George", lastName="Franklin",
                              address="110 W. Liberty St.", city=city, telephone="6085551023"))
        try:
            api(f"/vms/{vm}/ports/8080/owners/1/edit", "POST", data.encode(), raw_http=True)
        except HTTPError as exc:
            exc.close()
            if exc.code in (302, 303):
                return
            raise
        raise RuntimeError("missing owner edit redirect")

    # Cold agent startup shares the existing 240-second readiness budget.
    startup = time.monotonic() + 240
    clock(golden, startup)
    remaining = startup - time.monotonic()
    require(remaining > 0, "guest clock deadline exceeded")
    ready(golden, remaining)
    check(golden, "Madison")
    edit(golden, "NanoSeed")
    check(golden, "NanoSeed")
    snap = measured_post(f"/vms/{golden}/snapshot")["id"]
    ids = set()
    cities = {golden: "NanoSeed"}
    for index in range(1, 4):
        if pace_forks:
            pace()
        child = measured_post(f"/snapshots/{snap}/fork")["vm"]["id"]
        require(child not in cities, "reused VM id")
        identity, ack = [bytes(api(f"/vms/{child}/files?path=/run/nanovm/{name}")["content"]).strip()
                         for name in ("fork_id", "fork_hook_done")]
        require(identity and identity == ack and identity not in ids, "invalid Java acknowledgment")
        ids.add(identity)
        print(f"vm={child} distinct matching Java acknowledgment")
        clock(child)
        ready(child, 20)
        check(child, "NanoSeed")
        cities[child] = f"NanoFork{index}"
        edit(child, cities[child])
    require(sorted(row["id"] for row in api("/vms")["vms"]) == sorted(cities), "fleet inventory")
    for vm, city in cities.items():
        check(vm, city)


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    for name in ("kernel", "archive", "server", "worker", "jailer"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--pace-forks", action="store_true",
                        help="wait up to 60 s for full memory PSI avg10 below 1 before each fork")
    args = parser.parse_args()
    args.app = "petclinic"
    args.output.absolute().mkdir(mode=0o700)
    run_private(args, 2048, "initramfs+fork-hook",
                partial(exercise, pace_forks=args.pace_forks), oom_count())
