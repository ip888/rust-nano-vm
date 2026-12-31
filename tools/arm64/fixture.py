"""Assemble only pinned AArch64 inputs. Never unpack a package to the host."""
import hashlib
import io
import lzma
import os
import stat
from pathlib import Path
import sys
import tarfile

HERE = Path(__file__).resolve().parent
MODULES = ("virtio_mmio", "vsock", "vmw_vsock_virtio_transport_common", "vmw_vsock_virtio_transport")


def require(ok, message):
    if not ok:
        raise ValueError(message)


def pinned(path, expected):
    limit = 32 << 20
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as stream:
        info = os.fstat(stream.fileno())
        require(stat.S_ISREG(info.st_mode) and 0 < info.st_size <= limit, "bad input type or size")
        data = stream.read(info.st_size + 1)
        require(len(data) == info.st_size, "input size changed")
    require(hashlib.sha256(data).hexdigest() == expected, f"wrong SHA-256 for {path}")
    return data


def members(blob, names):
    # The .deb digest is checked before opening either container. Only
    # explicitly named regular files can be copied into the guest archive.
    require(blob.startswith(b"!<arch>\n"), "not a Debian archive")
    cursor = 8
    while cursor + 60 <= len(blob):
        header = blob[cursor:cursor + 60]
        length = int(header[48:58])
        cursor += 60
        if header[:16].strip().rstrip(b"/") == b"data.tar.xz":
            payload = blob[cursor:cursor + length]
            break
        cursor += length + length % 2
    else:
        raise ValueError("missing data.tar.xz")
    result = {}
    with tarfile.open(fileobj=io.BytesIO(payload), mode="r|xz") as archive:
        for item in archive:
            if item.name in names:
                require(item.isfile() and item.name not in result, "invalid archive member")
                result[item.name] = archive.extractfile(item).read()
    require(set(result) == set(names), "missing package file")
    return result


def newc(entries):
    buf = bytearray()
    for ino, (name, mode, data, major, minor) in enumerate(entries, 1):
        path = name.encode() + b"\0"
        fields = (ino, mode, 0, 0, 1, 0, len(data), 0, 0, major, minor, len(path), 0)
        buf.extend(b"070701" + b"".join(b"%08x" % x for x in fields) + path)
        buf.extend(bytes(-len(buf) % 4))
        buf.extend(data)
        buf.extend(bytes(-len(buf) % 4))
    buf.extend(bytes(-len(buf) % 512))
    return buf


def assemble(kernel, busybox, agent):
    prefix = "./usr/lib/modules/6.12.117+deb13-cloud-arm64/kernel/"
    modules = {name: prefix + ("drivers/virtio/" if name == "virtio_mmio" else "net/vmw_vsock/")
               + name + ".ko.xz" for name in MODULES}
    image = "./boot/vmlinuz-6.12.117+deb13-cloud-arm64"
    files = members(kernel, [image, *modules.values()])
    bb = members(busybox, ["./usr/bin/busybox"])["./usr/bin/busybox"]
    for elf in (agent, bb):
        require(elf[:6] == b"\x7fELF\x02\x01" and elf[18:20] == b"\xb7\x00", "wrong ELF target")
    entries = [(folder, 0o40755, b"", 0, 0)
               for folder in ("bin", "dev", "modules", "proc", "run", "sys", "tmp")]
    entries += [("dev/console", 0o20600, b"", 5, 1), ("dev/null", 0o20666, b"", 1, 3),
                ("init", 0o100755, (HERE / "init").read_bytes(), 0, 0),
                ("bin/busybox", 0o100755, bb, 0, 0),
                ("bin/nanovm-agent", 0o100755, agent, 0, 0),
                ("sample", 0o100444, b"NanoVM ARM64 fixture v1\n", 0, 0)]
    for name, path in modules.items():
        entries.append((f"modules/{name}.ko", 0o100444, lzma.decompress(files[path]), 0, 0))
    entries.append(("TRAILER!!!", 0, b"", 0, 0))
    return files[image], newc(entries)


def main(cache, agent_path, out):
    pins = {name: digest for digest, name in
            (line.split() for line in (HERE / "SHA256SUMS").read_text().splitlines())}
    image, ramfs = assemble(pinned(cache / "linux.deb", pins["linux.deb"]),
                            pinned(cache / "busybox.deb", pins["busybox.deb"]),
                            pinned(agent_path, pins["nanovm-agent"]))
    for filename, data in (("Image", image), ("initramfs.cpio", ramfs)):
        digest = hashlib.sha256(data).hexdigest()
        print(digest, filename)
        require(digest == pins[filename], f"fixture drift in {filename}")
    out.mkdir(mode=0o700)
    (out / "Image").write_bytes(image)
    (out / "initramfs.cpio").write_bytes(ramfs)


if __name__ == "__main__":
    main(*map(Path, sys.argv[1:]))
