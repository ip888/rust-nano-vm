"""Verify a published archive against the same digest the download page uses."""
import json
import os
from pathlib import Path
import platform
import subprocess
import sys
import tempfile


def capabilities():
    if sys.platform == "linux":
        import fcntl
        try:
            with open("/dev/kvm", "r+b", buffering=0) as device:
                print("KVM API", fcntl.ioctl(device, 0xAE00))
        except OSError as exc:
            print("KVM unavailable", exc)
    elif sys.platform == "darwin":
        # Reports host capability only. No virtual machine is configured or started.
        subprocess.run(["/usr/bin/xcrun", "swift", "-e", """
import Virtualization
#if arch(arm64)
if #available(macOS 15.0, *) {
    print("VZ nested virtualization supported", VZGenericPlatformConfiguration.isNestedVirtualizationSupported)
}
#else
print("Intel Mac, no Apple Silicon nested backend")
#endif
"""], check=True, timeout=90)
    elif sys.platform == "win32":
        wsl = Path(os.environ["SystemRoot"]) / "System32/wsl.exe"
        if not wsl.exists():
            print("WSL unavailable")
            return
        try:
            listing = subprocess.run([str(wsl), "--list", "--running", "--quiet"], stdin=subprocess.DEVNULL,
                                     capture_output=True, timeout=15)
            print("WSL running list exit", listing.returncode)
            if not listing.returncode:
                print("Running distributions", len(listing.stdout.decode("utf-16-le", errors="replace").splitlines()))
            print("No distribution started. KVM inside WSL remains unverified.")
        except (OSError, subprocess.TimeoutExpired) as exc:
            print("WSL check unavailable", exc)


def documented_run(dist, system, name, digest):
    """Run the exact shell commands a first-time user sees, after pin verification."""
    stem = name.removesuffix(".zip").removesuffix(".tar.gz")
    if system == "windows":
        shell = ["pwsh", "-NoProfile", "-NonInteractive", "-Command"]
        hash_command = f"(Get-FileHash -Algorithm SHA256 {name}).Hash"
        extract = f"Expand-Archive -LiteralPath {name} -DestinationPath . -ErrorAction Stop"
        executable = r".\nanovm-demo.exe"
    else:
        shell = ["/bin/sh", "-ec"]
        hash_command = ("shasum -a 256 " if system == "macos" else "sha256sum ") + name
        extract = "tar -xzf " + name
        executable = "./nanovm-demo"

    def invoke(folder, command):
        print("Shell", shell[0], command, flush=True)
        result = subprocess.run([*shell, command], cwd=folder, check=True, capture_output=True,
                                encoding="utf-8", timeout=30)
        print(result.stdout, flush=True)
        return result.stdout

    if invoke(dist, hash_command).split()[0].lower() != digest:
        raise ValueError("native digest mismatch")
    invoke(dist, extract)
    enter = f"cd {stem}\n"
    info = json.loads(invoke(dist, enter + executable + " doctor"))
    if info["os"] != system or info["backend"] != "simulation" or info["version"] != "0.1.0-rc1":
        raise ValueError("unexpected demo identity")
    lines = invoke(dist, enter + executable + " run --workers 2")
    rows = [json.loads(line) for line in lines.splitlines()]
    jobs = rows[2]["results"]
    if (len(jobs) != 2 or len({job["fork_id"] for job in jobs}) != 2
            or any(job["counter"] != 1 or job["fixture"] != "WarmSeed" for job in jobs)
            or rows[3]["guests"] or not rows[-1]["cleaned"]):
        raise ValueError("unexpected state or incomplete cleanup")
    # Check the guide's glob variant with the archive alone in the folder.
    with tempfile.TemporaryDirectory() as isolated:
        import shutil
        shutil.copyfile(dist / name, Path(isolated) / name)
        glob = "*.zip" if system == "windows" else "*.tar.gz"
        if invoke(isolated, hash_command.replace(name, glob)).split()[0].lower() != digest:
            raise ValueError("guide digest mismatch")
        invoke(isolated, extract.replace(name, "(Get-Item *.zip).Name" if system == "windows" else glob))
        if not (Path(isolated) / stem / executable[2:]).is_file():
            raise ValueError("guide extraction failed")
    print("SHELL PASS", system, info["arch"], name, digest)


def main():
    script = Path(__file__).resolve().with_name("demo-package.py")
    catalog = json.loads((script.parents[1] / "web/app/portable.json").read_text())
    target = sys.argv[1]
    arch, vendor, *_ = target.split("-")
    system = {"apple": "macos", "unknown": "linux", "pc": "windows"}[vendor]
    key = f"{system}-{arch}"
    digest = catalog[key]
    extension = ".zip" if system == "windows" else ".tar.gz"
    name = f"nanovm-demo-0.1.0-rc1-{key}{extension}"
    url = "https://github.com/ip888/rust-nano-vm/releases/download/demo-v0.1.0-rc1/"
    print("Host", platform.platform(), platform.machine(), flush=True)
    with tempfile.TemporaryDirectory() as tmp:
        dist = Path(tmp) / "dist"
        dist.mkdir()
        for file in [name, name + ".sha256"]:
            subprocess.run(["curl", "--proto", "=https", "--proto-redir", "=https", "--retry", "2",
                            "--max-time", "90", "-fsSL", "-o", str(dist / file), url + file], check=True)
        if (dist / (name + ".sha256")).read_text() != f"{digest}  {name}\n":
            raise ValueError("release checksum differs from site pin")
        subprocess.run([sys.executable, "-IB", str(script), "verify", target], cwd=tmp, check=True, timeout=120)
        documented_run(dist, system, name, digest)
    capabilities()


if __name__ == "__main__":
    main()
