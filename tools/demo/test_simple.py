"""Contract tests only. Real host acceptance runs from the staged bundle."""
import contextlib
import hashlib
import io
import json
from pathlib import Path
import tempfile
import unittest
import time
import signal
from unittest.mock import patch

import simple


class SimpleTests(unittest.TestCase):
    def test_input_must_be_explicit(self):
        cli = simple.parser()
        for bad in ("../bad", "a;b", "Sample", "missing"):
            with self.assertRaises(RuntimeError):
                simple.validate(cli.parse_args(["run", bad, "--once"]))
        for args in (["run", "sample", "--binary", "guest", "--once"],
                     ["run", "mine", "--manifest", "guest", "--once"],
                     ["run", "sample", "--port", "9000", "--once"]):
            with self.assertRaises(RuntimeError):
                simple.validate(cli.parse_args(args))
        with self.assertRaises(ValueError):
            cli.parse_args(["setup", "--download", "--package", "guest"])
        simple.validate(cli.parse_args(["run", "sample", "--once"]))

    def test_consent_before_download(self):
        args = simple.parser().parse_args(["setup"])
        with patch("simple.session.BUSYBOX") as target, patch("simple.session.setup") as setup, \
                patch("simple.host_check"), patch("simple.Admission"), patch("simple.capacity"):
            target.exists.return_value = False
            with self.assertRaisesRegex(RuntimeError, "download"):
                simple.install(args, Path("."))
            setup.assert_not_called()

    def test_no_implicit_download_on_disappearing_tool(self):
        with tempfile.TemporaryDirectory() as d, patch("local_setup.build_opener") as download:
            with self.assertRaisesRegex(ValueError, "download"):
                simple.session.setup(Path(d)/"gone", allow_download=False)
            download.assert_not_called()

    @unittest.skipUnless(hasattr(signal, "setitimer"), "Linux package deadline")
    def test_slow_body_cannot_reset_deadline(self):
        with self.assertRaisesRegex(simple.session.DeadlineExceeded, "timed out") as caught:
            with simple.session.wall_limit(0.05):
                for _ in range(100):
                    time.sleep(0.01)
        self.assertEqual(simple.failure(caught.exception)[0], 124)
        self.assertEqual(signal.getitimer(signal.ITIMER_REAL)[0], 0)

    def test_safe_output(self):
        row = {"ready": "private", "http": 200}
        out = simple.proof(row)
        self.assertEqual(out["response_sha256"], hashlib.sha256(b"private").hexdigest())
        self.assertNotIn("private", str(out))

    def test_invalid_checksum_and_traversal(self):
        with tempfile.TemporaryDirectory() as d, patch("simple.ROOT", Path(d)):
            root = Path(d)
            (root/"bad").write_bytes(b"changed")
            for path in ("../bad", "/etc/passwd", "bad"):
                (root/"SHA256SUMS").write_text("0"*64 + "  " + path)
                with self.assertRaises(RuntimeError):
                    simple.verify()

    def test_busy_timeout_and_interrupt(self):
        for reason in ("ram", "disk", "budget", "pressure"):
            code, row = simple.failure(simple.Busy(dict(reason=reason)))
            self.assertEqual((code, row["reason"]), (75, reason))
        self.assertEqual(simple.failure(TimeoutError())[0], 124)
        self.assertEqual(simple.failure(KeyboardInterrupt())[0], 130)

    def test_bad_command_is_single_json_object(self):
        with contextlib.redirect_stdout(io.StringIO()) as output, patch("os.umask"):
            self.assertNotEqual(simple.main(["bogus", "--json"]), 0)
        self.assertEqual(json.loads(output.getvalue())["event"], "error")

    @unittest.skipUnless(hasattr(signal, "setitimer"), "Unix package")
    def test_unix_transport(self):
        import socket
        import threading
        from urllib.request import build_opener, ProxyHandler
        from smoke import UnixHTTP, NoRedirect

        with tempfile.TemporaryDirectory() as directory, socket.socket(socket.AF_UNIX) as server:
            path = Path(directory)/"api"
            server.bind(str(path))
            server.listen()
            server.settimeout(3)
            def reply():
                with server.accept()[0] as stream:
                    stream.settimeout(3)
                    stream.recv(4096)
                    stream.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
            thread = threading.Thread(target=reply)
            thread.start()
            try:
                client = build_opener(ProxyHandler({}), NoRedirect(), UnixHTTP(path))
                with client.open("http://localhost/v1/vms", timeout=3) as response:
                    self.assertEqual(response.read(), b"ok")
            finally:
                thread.join(4)
