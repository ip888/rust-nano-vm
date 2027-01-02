"""Build one deterministic initramfs from explicitly named, trusted local files."""
import gzip
import hashlib
import json
import os
import re
import shlex
import stat
import struct
from pathlib import Path

MIB = 1024 * 1024
BUSYBOX = "7ae95c260622412ceba6eb9f45d68f616cdc091a1d71d6c0a08b5875bb2c31dd"


def check(ok, reason):
    if not ok:
        raise ValueError(reason)


def static_elf(blob):
    """Accept a narrow ET_EXEC subset. Never invoke a loader or ldd."""
    elf_headers(blob, dynamic=False)


def elf_headers(blob, dynamic):
    if blob.startswith((b"PK\x03\x04", b"PK\x05\x06")):
        raise ValueError("JAR or ZIP archive. This package needs a Linux amd64 ELF executable. "
                         "For Java use the source Quickstart in docs/java-cold-start-quickstart.md")
    if blob.startswith(b"#!"):
        raise ValueError("Script detected. This package needs a Linux amd64 ELF executable. "
                         "Try ./nanovm app run sample or supply a trusted static server")
    if blob.startswith(b"MZ"):
        raise ValueError("PE/Windows executable. Cross-compile for Linux amd64")
    if blob[:4] in (b"\xcf\xfa\xed\xfe", b"\xfe\xed\xfa\xcf", b"\xca\xfe\xba\xbe",
                    b"\xce\xfa\xed\xfe", b"\xfe\xed\xfa\xce"):
        raise ValueError("Mach-O executable. Cross-compile for Linux amd64")
    check(len(blob) >= 64 and blob[:4] == b"\x7fELF", "expected a Linux amd64 ELF executable")
    check(blob[4:7] == b"\x02\x01\x01" and blob[7] in (0, 3),
          "expected a little-endian 64-bit Linux amd64 ELF")
    kind, machine, version, entry, offset = struct.unpack_from("<HHIQQ", blob, 16)
    check(machine == 62, "wrong architecture (including ARM). Rebuild for Linux amd64")
    size, stride, count = struct.unpack_from("<HHH", blob, 52)
    check(version == 1 and size == 64 and stride == 56 and 0 < count <= 128
          and 64 <= offset <= len(blob) - count * stride, "malformed ELF program headers")
    headers = []
    executable = False
    for n in range(count):
        tag, flags, start, addr, _, length, memory, align = struct.unpack_from(
            "<IIQQQQQQ", blob, offset + n * stride)
        headers.append((tag, start, addr, length))
        check(dynamic or tag not in (2, 3), "dynamic ELF or interpreter. Use CGO_ENABLED=0 or Rust musl with static relocation")
        check(start + length <= len(blob), "truncated ELF segment")
        if tag == 1:
            check(length <= memory and addr + memory <= 1 << 47
                  and (addr - start) % 4096 == 0
                  and (align <= 1 or (align & (align - 1) == 0 and (addr - start) % align == 0)),
                  "malformed ELF load segment")
            executable |= bool(flags & 1 and addr <= entry < addr + length)
    if dynamic:
        check(kind in (2, 3) and executable, "expected ET_EXEC or PIE with executable entry point")
    else:
        check(kind == 2 and executable, "expected static ET_EXEC with a file-backed executable entry point")
    return headers


def unique(pairs):
    check(len(dict(pairs)) == len(pairs), "duplicate manifest field")
    return dict(pairs)


def name(value):
    check(isinstance(value, str) and re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,79}", value),
          "use plain non-hidden filenames in the manifest directory")
    return value


def parse(data):
    cfg = json.loads(data, object_pairs_hook=unique)
    check(type(cfg) is dict and set(cfg) <= {
        "binary", "args", "fixtures", "memory_mib", "guest_port", "ready_file", "fork_ack"},
        "unknown manifest field")
    name(cfg.get("binary"))
    argv = cfg.setdefault("args", [])
    check(type(argv) is list and len(argv) <= 32 and all(
        type(a) is str and len(a.encode()) <= 1024 and a.isprintable() for a in argv),
        "args must be a short array of printable strings")
    files = cfg.setdefault("fixtures", [])
    check(type(files) is list and len(files) <= 16, "expected up to 16 named fixtures")
    names = [name(f) for f in files]
    check(len(set(names + [cfg["binary"]])) == len(names) + 1, "duplicate input")
    memory = cfg.setdefault("memory_mib", 256)
    check(type(memory) is int and 128 <= memory <= 512, "memory_mib must be 128..512")
    check(("guest_port" in cfg) != ("ready_file" in cfg), "choose guest_port or ready_file")
    if "guest_port" in cfg:
        check(type(cfg["guest_port"]) is int and 1024 <= cfg["guest_port"] <= 65535,
              "use an unprivileged guest_port")
    else:
        name(cfg["ready_file"])
        check(cfg["ready_file"] != "fork-ack" and cfg.get("fork_ack") is True,
              "file readiness requires fork_ack=true and a separate ready file")
    check(type(cfg.setdefault("fork_ack", False)) is bool, "fork_ack must be boolean")
    return cfg


def read_at(folder, filename, limit, *, executable=False):
    # Walk only one level beneath an already opened directory. Never follow
    # symlinks, block on a FIFO, accept hard links or reopen validated bytes.
    # Check the entry before opening it as well (devices can have open side effects).
    info = os.stat(filename, dir_fd=folder, follow_symlinks=False)
    if stat.S_ISLNK(info.st_mode):
        raise OSError("symlink input rejected")
    check(stat.S_ISREG(info.st_mode), "regular files only")
    fd = os.open(filename, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=folder)
    with os.fdopen(fd, "rb") as stream:
        info = os.fstat(fd)
        check(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and 0 <= info.st_size <= limit,
              "expected a bounded regular file with one link")
        if executable:
            check(not info.st_mode & (stat.S_ISUID | stat.S_ISGID | stat.S_IWOTH),
                  "refusing a set-ID or world-writable binary")
        data = stream.read(limit + 1)
        check(len(data) == info.st_size, "input changed while reading")
        return data


def directory(path):
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    fd = os.open("/" if path.is_absolute() else ".", flags)
    try:
        for part in path.parts:
            if part == "/":
                continue
            check(part != "..", "use a path without parent traversal")
            child = os.open(part, flags, dir_fd=fd)
            os.close(fd)
            fd = child
        return fd
    except BaseException:
        os.close(fd)
        raise


def file_bytes(path, limit, *, executable=False):
    folder = directory(path.parent)
    try:
        return read_at(folder, path.name, limit, executable=executable)
    finally:
        os.close(folder)


def inputs(manifest, agent, busybox, runtime=None, oci=None):
    folder = directory(manifest.parent)
    try:
        cfg = parse(read_at(folder, manifest.name, 64 * 1024))
        if oci is None:
            app = read_at(folder, cfg["binary"], 32 * MIB, executable=True)
            data = {f: read_at(folder, f, MIB) for f in cfg["fixtures"]}
        else:
            from local_oci import load
            app, data = load(*oci, cfg)
        libraries = {}
        if runtime is None:
            static_elf(app)
        else:
            from dynamic_elf import resolve
            libraries = resolve(app, runtime)
    finally:
        os.close(folder)
    return with_runtime(cfg, app, data, agent, busybox, libraries)


def with_runtime(cfg, app, data, agent, busybox, libraries):
    agent = file_bytes(agent, 16 * MIB)
    static_elf(agent)
    bb = file_bytes(busybox, 4 * MIB)
    check(hashlib.sha256(bb).hexdigest() == BUSYBOX, "wrong BusyBox digest. See binary QuickStart")
    return cfg, app, data, agent, bb, libraries


def archive(stream, cfg, app, data, agent, bb, libraries=None):
    # Only newc regular files and directories. No archive or link input.
    ino = 0

    def emit(path, mode, content=b""):
        nonlocal ino
        ino += 1
        raw = path.encode() + b"\0"
        fields = (ino, mode, 0, 0, 1, 0, len(content), 0, 0, 0, 0, len(raw), 0)
        stream.write(b"070701" + b"".join(b"%08x" % x for x in fields))
        stream.write(raw + bytes(-(110 + len(raw)) % 4))
        stream.write(content)
        stream.write(bytes(-len(content) % 4))

    for folder in ("bin", "etc", "data", "nanovm", "proc", "dev", "sys", "run", "tmp"):
        emit(folder, 0o40755)
    emit("etc/passwd", 0o100444, b"root:x:0:0:root:/:/bin/sh\nnobody:x:65534:65534:nobody:/tmp:/bin/sh\n")
    emit("etc/group", 0o100444, b"root:x:0:\nnobody:x:65534:\n")
    emit("bin/sh", 0o100755, bb)
    emit("nanovm/busybox", 0o100755, bb)
    emit("nanovm/agent", 0o100755, agent)
    here = Path(__file__).parent
    emit("init", 0o100755, (here / "guest-init.sh").read_bytes())
    emit("nanovm/clock", 0o100755, (here / "guest-clock.sh").read_bytes())
    if "guest_port" not in cfg:
        emit("nanovm/offline", 0o100444)
    command = shlex.join(["/app", *cfg["args"]])
    start = "set -eu\ncd /tmp\nexec /nanovm/busybox env -i " + command + "\n"
    emit("nanovm/start", 0o100444, start.encode())
    if libraries:
        for path in ("lib64", "lib", "lib/x86_64-linux-gnu"):
            emit(path, 0o40755)
        for path, content in sorted(libraries.items()):
            emit(path, 0o100555, content)
    emit("app", 0o100555, app)
    for filename in sorted(data):
        emit("data/" + name(filename), 0o100444, data[filename])
    emit("TRAILER!!!", 0)


def pack(manifest, agent, busybox, output, runtime=None, oci=None, *, sha256=None):
    values = inputs(manifest, agent, busybox, runtime, oci)
    return write_image(values, output, sha256)


def pack_binary(binary, port, agent, busybox, output, *, sha256):
    """Use the same checked bytes for validation, digest and archive without a staging copy."""
    cfg = parse(json.dumps({"binary": binary.name, "guest_port": port}))
    app = file_bytes(binary, 32 * MIB, executable=True)
    static_elf(app)
    return write_image(with_runtime(cfg, app, {}, agent, busybox, {}), output, sha256)


def write_image(values, output, sha256):
    if sha256 is not None:
        check(hashlib.sha256(values[1]).hexdigest() == sha256, "binary SHA-256 mismatch")
    parent = directory(output.parent)
    try:
        os.mkdir(output.name, mode=0o700, dir_fd=parent)
        folder = os.open(output.name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=parent)
    finally:
        os.close(parent)
    try:
        fd = os.open("guest.cpio.gz", os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=folder)
        with os.fdopen(fd, "wb") as dest, gzip.GzipFile(
                filename="", fileobj=dest, mode="wb", mtime=0, compresslevel=1) as stream:
            archive(stream, *values)
    finally:
        os.close(folder)
    return values[0]
