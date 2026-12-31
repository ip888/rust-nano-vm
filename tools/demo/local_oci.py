"""Read a digest-selected, uncompressed OCI scratch image without extraction."""
import hashlib
import json
import re
import tarfile

from static_image import MIB, check, file_bytes, name, unique

PREFIX = "application/vnd.oci.image."
INDEX = PREFIX + "index.v1+json"
MANIFEST = PREFIX + "manifest.v1+json"
CONFIG = PREFIX + "config.v1+json"
LAYER = PREFIX + "layer.v1.tar"
PLATFORM = {"architecture": "amd64", "os": "linux"}
LIMIT = 40 * MIB


def document(raw):
    check(len(raw) <= 65536, "oversize OCI metadata")
    try:
        obj = json.loads(raw.decode("utf-8"), object_pairs_hook=unique)
    except RecursionError as exc:
        raise ValueError("excessive OCI metadata depth") from exc
    check(type(obj) is dict, "expected OCI object")
    return obj


def content(root, desc, media, cap):
    check(type(desc) is dict and set(desc) <= {"mediaType", "digest", "size", "platform"}
          and desc.get("mediaType") == media and desc.get("platform", PLATFORM) == PLATFORM,
          "unsupported descriptor or platform")
    digest, size = desc.get("digest"), desc.get("size")
    check(type(digest) is str and re.fullmatch("sha256:[0-9a-f]{64}", digest)
          and type(size) is int and 0 < size <= cap, "invalid digest or blob size")
    raw = file_bytes(root / "blobs" / "sha256" / digest[7:], size)
    check(len(raw) == size and hashlib.sha256(raw).hexdigest() == digest[7:], "OCI blob mismatch")
    return raw


def overlay(files, raw):
    # Direct ustar blocks only. Reject PAX/GNU extensions, compression and
    # links before a tar reader could follow or expand their metadata.
    check(1024 <= len(raw) <= LIMIT and len(raw) % 512 == 0, "bad layer length")
    new, seen, removed = {}, set(), set()
    cursor = 0
    while cursor < len(raw):
        block = raw[cursor:cursor + 512]
        if not any(block):
            check(len(raw) - cursor >= 1024 and not any(raw[cursor:]), "bad tar trailer")
            break
        check(block[257:265] == b"ustar\x0000" and len(seen) < 64, "expected bounded ustar layer")
        try:
            item = tarfile.TarInfo.frombuf(block, "ascii", "strict")
        except tarfile.HeaderError as exc:
            raise ValueError("bad tar header") from exc
        cursor += 512
        key = item.name
        check(key not in seen and item.type in (tarfile.REGTYPE, tarfile.DIRTYPE)
              and not item.linkname and not item.mode & 0o7000, "duplicate or unsafe tar entry")
        seen.add(key)
        check(0 <= item.size <= len(raw) - cursor, "truncated layer")
        if item.isdir():
            check(key == "data" and not item.size and item.mode & 1, "unsupported directory")
            continue
        parent, _, leaf = key.rpartition("/")
        check(key == leaf or (parent == "data" and key == "data/" + leaf), "unsafe guest path")
        if leaf.startswith(".wh."):
            check(not item.size, "whiteout must be empty")
            if leaf == ".wh..wh..opq":
                removed.update(k for k in files if not parent or k.startswith("data/"))
            elif parent:
                removed.add("data/" + name(leaf[4:]))
            elif leaf == ".wh.data":
                removed.update(k for k in files if k.startswith("data/"))
            else:
                check(leaf == ".wh.app", "unsupported whiteout")
                removed.add("app")
        else:
            check(key == "app" or (parent and name(leaf)), "only app and data files allowed")
            check(item.mode & 4 and item.size <= (32 * MIB if key == "app" else MIB),
                  "unreadable or oversize file")
            check(key != "app" or item.mode & 1, "app must be executable by nobody")
            new[key] = raw[cursor:cursor + item.size]
        cursor += (item.size + 511) // 512 * 512
    else:
        raise ValueError("missing tar trailer")
    # Whiteouts target only lower layers, independent of archive order.
    for key in removed:
        files.pop(key, None)
    files.update(new)


def load(root, digest, cfg):
    check(document(file_bytes(root / "oci-layout", 4096)) == {"imageLayoutVersion": "1.0.0"},
          "expected OCI image layout")
    index = document(file_bytes(root / "index.json", 65536))
    entries = index.get("manifests")
    check(set(index) <= {"mediaType", "schemaVersion", "manifests"}
          and index.get("schemaVersion") == 2 and index.get("mediaType", INDEX) == INDEX
          and type(entries) is list and all(type(x) is dict for x in entries), "bad OCI index")
    matches = [x for x in entries if x.get("digest") == digest]
    check(len(matches) == 1 and matches[0].get("platform") == PLATFORM, "select one linux/amd64 manifest")
    manifest = document(content(root, matches[0], MANIFEST, 65536))
    layers = manifest.get("layers")
    check(set(manifest) == {"schemaVersion", "mediaType", "config", "layers"}
          and manifest.get("schemaVersion") == 2 and manifest.get("mediaType") == MANIFEST
          and type(layers) is list and 1 <= len(layers) <= 8, "unsupported image manifest")
    config = document(content(root, manifest["config"], CONFIG, 65536))
    check(set(config) == {"architecture", "os", "config", "rootfs"}
          and all(config.get(k) == v for k, v in PLATFORM.items()), "wrong OCI configuration")
    launch = config["config"]
    check(type(launch) is dict and set(launch) <= {"Entrypoint", "Cmd", "WorkingDir", "User"}
          and launch.get("WorkingDir") == "/tmp" and launch.get("User") == "65534"
          and type(launch.get("Entrypoint")) is list and launch["Entrypoint"][:1] == ["/app"]
          and type(launch.get("Cmd", [])) is list and cfg["binary"] == "app"
          and launch["Entrypoint"][1:] + launch.get("Cmd", []) == cfg["args"],
          "expected explicit /app launch matching the trusted manifest, UID 65534 in /tmp")
    files, remaining, ids = {}, LIMIT, []
    for layer in layers:
        data = content(root, layer, LAYER, remaining)
        remaining -= len(data)
        ids.append(layer["digest"])
        overlay(files, data)
    check(config["rootfs"] == {"type": "layers", "diff_ids": ids}, "layer order or diff ID mismatch")
    check(set(files) == {"app", *("data/" + f for f in cfg["fixtures"])}, "unexpected final image files")
    return files["app"], {f: files["data/" + f] for f in cfg["fixtures"]}
