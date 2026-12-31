"""Generate only synthetic images, without Docker or an image registry."""
import hashlib
import io
import json
from pathlib import Path
import tarfile
import tempfile
import unittest

import local_oci as oci


def layer(entries):
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w", format=tarfile.USTAR_FORMAT) as tar:
        for path, value in entries:
            item = tarfile.TarInfo(path)
            item.mode = 0o555 if path == "app" else 0o444
            if isinstance(value, tuple):
                item.type, item.linkname = value
                value = b""
            item.size = len(value)
            tar.addfile(item, io.BytesIO(value))
    return buf.getvalue()


def layout(root, app=b"app", args=None, platform=None, launch=None, ids=None):
    folder = root / "blobs/sha256"
    folder.mkdir(parents=True)
    (root / "oci-layout").write_text('{"imageLayoutVersion":"1.0.0"}')

    def store(media, obj):
        data = obj if isinstance(obj, bytes) else json.dumps(obj).encode()
        digest = hashlib.sha256(data).hexdigest()
        (folder / digest).write_bytes(data)
        return dict(digest="sha256:" + digest, mediaType=media, size=len(data))

    layers = [
        store(oci.LAYER, layer([("app", app), ("data/old", b"old")])),
        store(oci.LAYER, layer([("data/fixture.txt", b"WarmSeed\n"), ("data/.wh.old", b"")])),
    ]
    config = store(oci.CONFIG, dict(oci.PLATFORM,
        rootfs={"type": "layers", "diff_ids": ids or [x["digest"] for x in layers]},
        config=dict({"Entrypoint": ["/app"], "Cmd": args or [], "User": "65534",
                     "WorkingDir": "/tmp"}, **(launch or {}))))
    desc = store(oci.MANIFEST, dict(schemaVersion=2, mediaType=oci.MANIFEST, config=config, layers=layers))
    desc["platform"] = platform or oci.PLATFORM
    (root / "index.json").write_text(json.dumps(dict(schemaVersion=2, manifests=[desc])))
    return desc["digest"]


class LayoutTest(unittest.TestCase):
    cfg = dict(binary="app", args=[], fixtures=["fixture.txt"])

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def test_overlay(self):
        digest = layout(self.root)
        self.assertEqual(oci.load(self.root, digest, self.cfg), (b"app", {"fixture.txt": b"WarmSeed\n"}))
        for path in ("data/.wh..wh..opq", ".wh.data"):
            files = {"data/old": b"remove", "app": b"keep"}
            oci.overlay(files, layer([("data/new", b"new"), (path, b"")]))
            self.assertEqual(files, {"data/new": b"new", "app": b"keep"})

    def test_reject_unsupported_index_metadata(self):
        digest = layout(self.root)
        index = self.root / "index.json"
        index.write_text(json.dumps(dict(json.loads(index.read_text()), annotations={})))
        with self.assertRaisesRegex(ValueError, "index"):
            oci.load(self.root, digest, self.cfg)

    def test_unsafe_layer(self):
        for entry in [("../app", b""), ("/app", b""), ("data//a", b""), ("data/.", b""),
                      ("data/.wh.bad", b"bad"), ("app", (tarfile.SYMTYPE, "x")),
                      ("app", (tarfile.LNKTYPE, "x")), ("app", (tarfile.CHRTYPE, "")),
                      ("app", (tarfile.FIFOTYPE, "")), ("data/a", b"x" * (oci.MIB+1))]:
            with self.subTest(entry=entry[0]), self.assertRaises(ValueError):
                oci.overlay({}, layer([entry]))
        for raw in (layer([("app", b""), ("app", b"")]), layer([("app", b"ok")])[:1024],
                    layer([]) + b"x"*512):
            with self.assertRaises(ValueError):
                oci.overlay({}, raw)

    def test_platform_launch_and_layers(self):
        for i, kwargs in enumerate([dict(platform={"os": "linux", "architecture": "arm64"}),
                                    dict(launch={"Entrypoint": ["/bin/sh"]}), dict(args=["different"]),
                                    dict(launch={"User": "0"}), dict(launch={"Env": ["LD_PRELOAD=x"]}),
                                    dict(ids=["sha256:" + "a"*64])]):
            root = self.root / str(i)
            with self.subTest(i=i), self.assertRaises(ValueError):
                oci.load(root, layout(root, **kwargs), self.cfg)

    def test_tampered_and_linked_metadata(self):
        digest = layout(self.root)
        with self.assertRaises(ValueError):
            oci.load(self.root, "sha256:" + "f"*64, self.cfg)
        path = self.root / "blobs/sha256" / digest[7:]
        path.write_bytes(b"X" + path.read_bytes()[1:])
        with self.assertRaisesRegex(ValueError, "mismatch"):
            oci.load(self.root, digest, self.cfg)
        path.unlink()
        path.symlink_to(self.root / "index.json")
        with self.assertRaises(OSError):
            oci.load(self.root, digest, self.cfg)

    def test_limits_and_compression(self):
        for media, size in [(oci.LAYER, oci.LIMIT + 1), (oci.LAYER + "+gzip", 20)]:
            with self.assertRaises(ValueError):
                oci.content(self.root, dict(mediaType=media, digest="sha256:" + "0"*64,
                                            size=size), oci.LAYER, oci.LIMIT)
