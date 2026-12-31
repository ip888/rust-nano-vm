"""Package or replay one native release archive. No repository access at runtime."""
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import threading
from pathlib import Path

VERSION = "0.1.0-rc1"
OUT = Path("dist").resolve()


def package(target, base, exe, kind):
    OUT.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        stage = Path(tmp) / base
        stage.mkdir()
        binary = Path(os.environ.get("CARGO_TARGET_DIR", "target")) / target / "release" / exe
        for path in (binary, Path("crates/portable/README.md"), Path("LICENSE-MIT"), Path("LICENSE-APACHE")):
            shutil.copy2(path, stage)
        archive = Path(shutil.make_archive(str(OUT / base), kind, tmp, base))
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        Path(str(archive) + ".sha256").write_bytes(f"{digest}  {archive.name}\n".encode())


def replay(archive, base, exe, system, arch):
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    record = f"{digest}  {archive.name}\n"
    if Path(str(archive) + ".sha256").read_text() != record:
        raise ValueError("archive checksum mismatch")
    print(record, platform.platform(), platform.machine(), flush=True)
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        shutil.unpack_archive(archive, root, **({} if system == "windows" else {"filter": "data"}))
        folder = root / base
        assert sorted(p.name for p in folder.iterdir()) == ["LICENSE-APACHE", "LICENSE-MIT", "README.md", exe]
        binary = folder / exe
        if system == "windows":
            # The hosted runner has the VC redistributable installed. Running
            # there alone would miss this dependency on a clean desktop.
            runtime = re.search(rb"(?:vcruntime|msvcp|concrt)[0-9_]+[a-z0-9_]*[.]dll\x00",
                                binary.read_bytes(), re.IGNORECASE)
            if runtime:
                raise ValueError(f"unexpected external MSVC runtime {runtime.group()!r}")
        env = {k: v for k, v in os.environ.items() if k.upper() in ("SYSTEMROOT", "WINDIR")}
        env.update(HOME=tmp, USERPROFILE=tmp, TMPDIR=tmp, TEMP=tmp, TMP=tmp)
        before = set(root.rglob("*"))

        def check(args, lines="", code=0):
            proc = subprocess.run([str(binary), *args.split()], cwd=folder, env=env,
                                  input=lines, capture_output=True, encoding="utf-8", timeout=15)
            print(args, repr(lines), proc.returncode, proc.stdout, proc.stderr)
            assert proc.returncode == code and set(root.rglob("*")) == before
            if args.startswith("plan"):
                return proc.stdout
            rows = [json.loads(line) for line in proc.stdout.splitlines()]
            assert all(r["backend"] == "simulation" for r in rows)
            if args != "doctor":
                assert rows[-1]["event"] == "stop" and rows[-1]["cleaned"] is True
            return rows

        info, = check("doctor")
        assert (info["os"], info["arch"], info["version"]) == (system, arch, VERSION)
        assert info["uses_kvm"] is False and info["isolation"] is False
        commands = check("plan --workers 2")
        assert commands == "prepare\nsnapshot\nscale --workers 2\nstatus\nstop\n"
        for args, script, count in (("run --workers 4", "", 4),
                                    ("session", commands.replace("scale --", "scale\nscale --"), 3)):
            rows = check(args, script)
            assert [r["event"] for r in rows] == ["prepare", "snapshot"] + ["scale"] * (len(rows)-4) + ["status", "stop"]
            children = [c for row in rows for c in row.get("results", [])]
            assert len(children) == len(set(c["fork_id"] for c in children)) == count
            assert all(c["counter"] == 1 and c["fixture"] == "WarmSeed" for c in children)
            status = rows[-2]
            assert (status["guests"], status["snapshots"], status["forks"]) == (0, 1, count)
        check("session", "prepare\nsnapshot\n")
        for line in ["cancel", "scale --workers 10", "snapshot", "invalid"]:
            check("session", "prepare\nsnapshot\n" + line + "\n", 1)
        # Force a process interruption after an acknowledged snapshot.
        with subprocess.Popen([str(binary), "session"], cwd=folder, env=env, text=True,
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
            deadline = threading.Timer(15, proc.kill)
            deadline.start()
            try:
                proc.stdin.write("prepare\nsnapshot\n")
                proc.stdin.flush()
                for event in ("prepare", "snapshot"):
                    assert json.loads(proc.stdout.readline())["event"] == event
            finally:
                deadline.cancel()
                deadline.join()
                proc.terminate()
                proc.wait(timeout=10)
            assert proc.returncode != 0 and set(root.rglob("*")) == before
        print("PASS", system, arch, VERSION, digest, "interrupted", proc.returncode)


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("run with Python assertions enabled")
    mode, target = sys.argv[1:]
    os_name = {"apple": "macos", "pc": "windows", "unknown": "linux"}[target.split("-")[1]]
    cpu = target.split("-")[0]
    name = f"nanovm-demo-{VERSION}-{os_name}-{cpu}"
    windows = os_name == "windows"
    executable = "nanovm-demo.exe" if windows else "nanovm-demo"
    if mode == "build":
        package(target, name, executable, "zip" if windows else "gztar")
    elif mode != "verify":
        raise ValueError("expected build or verify")
    replay(OUT / (name + (".zip" if windows else ".tar.gz")), name, executable, os_name, cpu)
