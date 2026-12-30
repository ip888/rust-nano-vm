"""Opt-in Linux process and local Docker comparisons for repository demos only."""
import argparse
import json
import os
import re
import select
import signal
import subprocess
import tempfile
import time
import uuid
from contextlib import suppress
from pathlib import Path

from binary import check_row, now, require

DOCKER = ["docker", "--host", "unix:///var/run/docker.sock"]


def docker(*argv, **kwargs):
    return subprocess.run([*DOCKER, *argv], check=True, timeout=90, **kwargs)


def exchange(proc, request):
    proc.stdin.write(request + "\n")
    proc.stdin.flush()
    require(select.select([proc.stdout], [], [], 20)[0], "example response deadline")
    return json.loads(proc.stdout.readline())


def cleanup_container(name):
    # The CLI may exit before the engine removes its container. Scope any
    # fallback removal to a unique name and matching ownership label.
    def owned():
        return docker("ps", "-aq", "--no-trunc", "--filter", f"name=^/{name}$",
                      "--filter", f"label=nanovm.trial={name}", capture_output=True,
                      text=True).stdout.split()

    for container in owned():
        # Docker --rm may already be removing the container when the CLI
        # exits. Wait for the engine before trying to untag its image.
        try:
            docker("rm", "-f", container, capture_output=True)
        except subprocess.CalledProcessError:
            for _ in range(40):
                if container not in owned():
                    break
                time.sleep(0.25)
            else:
                raise
    require(not owned(), "benchmark container survived teardown")


def session(command, count, name=None, cwd=None):
    start = now()
    proc = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            text=True, cwd=cwd, env={"PATH": os.defpath, "NANOVM_DEMO_STDIO": "1"})
    rows = []
    try:
        seen = set()
        first = exchange(proc, "/")
        ready = now() - start
        check_row(first, 0, first["seed"], seen)
        for i in range(count):
            before = now()
            if i:
                check_row(exchange(proc, "/reset"), 0, first["seed"], seen)
            check_row(exchange(proc, "/work"), 1, first["seed"], seen)
            result = now() - before
            check_row(exchange(proc, "/work"), 2, first["seed"], seen)
            rows.append({"first_result_us": result, "work_us": now()-before})
        info = exchange(proc, "/memory")
        memory = {k: int(v) for k, v in re.findall(r"^(Rss|Pss):\s+(\d+)", info, re.MULTILINE)}
        require(len(memory) == 2, "missing process memory sample")
        end = now()
        proc.stdin.close()
        require(proc.wait(timeout=15) == 0, "example failed")
        print(json.dumps({"ready_us": ready, "work": rows, "app_kib": memory,
                              "cleanup_us": now()-end}), flush=True)
    finally:
        try:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=5)
            proc.stdout.close()
            with suppress(BrokenPipeError):
                proc.stdin.close()
        finally:
            if name:
                cleanup_container(name)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("demo", choices=("go", "rust"))
    parser.add_argument("--docker", action="store_true", help="also build a scratch image on local Docker")
    args = parser.parse_args()
    require(os.geteuid() != 0, "run unprivileged")
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp) / "example"
        script = Path(__file__).resolve().parent / "apps/static/build.sh"
        start = now()
        subprocess.run([script, root, args.demo], check=True, timeout=180)
        app = root / ("service" if args.demo == "go" else "worker")
        fixture = root / "fixture.txt"
        options = ["fixture.txt", "--stdio"] if args.demo == "go" else []
        print(f"build_us={now()-start} native process x3", flush=True)
        for _ in range(3):
            session([app, *options], 1, cwd=root)
        if not args.docker:
            return
        # The build context is a fresh directory containing only example files.
        app.chmod(0o555)
        fixture.chmod(0o444)
        (root / "Dockerfile").write_text(
            f"FROM scratch\nCOPY {app.name} /app\nCOPY fixture.txt /fixture.txt\n"
            "ENV NANOVM_DEMO_STDIO=1\nUSER 65534:65534\n"
            f'ENTRYPOINT {json.dumps(["/app", *options])}\n')
        tag = "nanovm-test-" + uuid.uuid4().hex
        start = now()
        try:
            docker("build", "--network=none", "--pull=false", "-t", tag, str(root))
            print(f"image_build_us={now()-start} cold x3 then one resident container x3", flush=True)
            for count in (1, 1, 1, 3):
                name = tag + "-" + uuid.uuid4().hex
                session([*DOCKER, "run", "--rm", "-i", "--name", name, "--pull=never",
                         "--label", f"nanovm.trial={name}",
                         "--read-only", "--network=none", "--cap-drop=ALL", "--pids-limit=32",
                         "--security-opt=no-new-privileges", "--memory=192m", "--cpus=1", tag],
                        count, name)
        finally:
            if docker("image", "ls", "-q", tag, capture_output=True).stdout.strip():
                docker("image", "rm", tag)
            require(not docker("image", "ls", "-q", tag, capture_output=True).stdout.strip(),
                    "benchmark image survived teardown")


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    main()
