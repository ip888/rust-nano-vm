"""Explicit, checksum-pinned BusyBox setup. Never run the downloaded package."""
import hashlib
import io
import os
from pathlib import Path
import tarfile
import tempfile
from http.client import HTTPSConnection

from static_image import BUSYBOX, MIB, check, file_bytes

PACKAGE_PATH = "/debian/pool/main/b/busybox/busybox-static_1.37.0-6+b9_amd64.deb"
PACKAGE = "598a3fd92bdafc34cd81196b2952ad36e910e47a4ecf162f8ce5e8e262598e53"


def extract(package):
    check(hashlib.sha256(package).hexdigest() == PACKAGE, "BusyBox package checksum mismatch")
    # Debian ar member headers have a fixed width. Read only the pinned payload.
    offset = 8
    while offset + 60 <= len(package):
        header = package[offset:offset + 60]
        size = int(header[48:58])
        offset += 60
        if header[:16].strip().rstrip(b"/") == b"data.tar.xz":
            with tarfile.open(fileobj=io.BytesIO(package[offset:offset + size]), mode="r:xz") as tar:
                entry = tar.getmember("./usr/bin/busybox")
                check(entry.isfile() and entry.size <= 4 * MIB, "invalid BusyBox entry")
                data = tar.extractfile(entry).read()
                check(hashlib.sha256(data).hexdigest() == BUSYBOX, "unexpected BusyBox build")
                return data
        offset += size + size % 2
    raise ValueError("missing BusyBox payload")


def setup(target: Path, package=None):
    if target.exists():
        check(hashlib.sha256(file_bytes(target, 4 * MIB)).hexdigest() == BUSYBOX,
              "existing guest/busybox differs. Use a fresh extraction")
        return
    if package:
        blob = file_bytes(package, 4 * MIB)
    else:
        connection = HTTPSConnection("deb.debian.org", timeout=30)
        try:
            connection.request("GET", PACKAGE_PATH)
            with connection.getresponse() as response:
                check(response.status == 200,
                      f"Debian HTTP {response.status}. Use setup --package with the pinned .deb")
                blob = response.read(4 * MIB)
        finally:
            connection.close()
    data = extract(blob)
    with tempfile.NamedTemporaryFile(dir=target.parent) as tmp:
        tmp.write(data)
        tmp.flush()
        os.link(tmp.name, target)
