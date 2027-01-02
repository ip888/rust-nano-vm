"""Typed guest reads must never turn a backend outage into a pending job."""
from concurrent.futures import CancelledError
from io import BytesIO
import json
import threading
import unittest
from unittest.mock import Mock
from urllib.error import HTTPError

from recovery import wait_file


def error(status, code):
    body = json.dumps({"error": {"code": code}}).encode()
    return HTTPError("local", status, "test", {}, BytesIO(body))


class ProbeTests(unittest.TestCase):
    def test_only_pending_retries(self):
        api = Mock(side_effect=[error(409, "guest_file_pending_v1"), {"content": [42]}])
        self.assertEqual(wait_file(api, 7, "/tmp/a&b", 3), b"*")
        first, second = api.call_args_list
        self.assertIn("path=%2Ftmp%2Fa%26b&probe_v1=true", first.args[0])
        self.assertLess(second.kwargs["timeout"], first.kwargs["timeout"])

    def test_no_false_success(self):
        for status, code in [(500, "guest_file_pending_v1"), (500, "backend"),
                             (409, "invalid_transition"), (404, "not_found"),
                             (403, "guest_file_forbidden_v1"), (502, "guest_file_transport_v1"),
                             (504, "guest_file_timeout_v1")]:
            api = Mock(side_effect=[error(status, code), {"content": [1]}])
            with self.assertRaises(HTTPError) as caught:
                wait_file(api, 7, "/tmp/result", 3)
            caught.exception.close()
            self.assertEqual(api.call_count, 1)

    def test_malformed_conflict_stops(self):
        for payload in (b"[]", b"{}", b"invalid", b"x"*4097):
            api = Mock(side_effect=HTTPError("local", 409, "test", {}, BytesIO(payload)))
            with self.assertRaises(HTTPError):
                wait_file(api, 7, "/tmp/result", 3)
            self.assertEqual(api.call_count, 1)

    def test_deadline_and_cancel(self):
        def missing(*args, **kwargs):
            raise error(409, "guest_file_pending_v1")
        api = Mock(side_effect=missing)
        with self.assertRaises(TimeoutError):
            wait_file(api, 7, "/tmp/result", .02)
        self.assertEqual(api.call_count, 1)
        cancel = threading.Event()
        def late(*args, **kwargs):
            cancel.set()
            return {"content": [42]}
        with self.assertRaises(CancelledError):
            wait_file(late, 7, "/tmp/result", 2, cancel)

    def test_reject_malformed_success_before_bytes_conversion(self):
        for value in (1000000000, True, "ok", None, [True], [-1], [256], [1.2]):
            api = Mock(return_value={"content": value})
            with self.assertRaisesRegex(RuntimeError, "invalid guest file"):
                wait_file(api, 7, "/tmp/result", 1)
            self.assertEqual(api.call_count, 1)

    def test_dribbling_header_success_and_pending_obey_lease_or_cancel(self):
        from http.client import HTTPConnection
        import socket
        import time
        from types import SimpleNamespace
        from smoke import file_response

        for prefix in (b"200 OK\r\nX-Slow: ", b"200 OK\r\n\r\n", b"409 Conflict\r\n\r\n"):
            for cancelling in (False, True):
                with self.subTest(prefix=prefix, cancelling=cancelling):
                    cancel = threading.Event()
                    client, server = socket.socketpair()
                    conn = HTTPConnection("localhost")
                    conn.sock = client

                    def dribble():
                        with server:
                            server.settimeout(1)
                            server.recv(4096)
                            server.sendall(b"HTTP/1.0 " + prefix)
                            for i in range(100):
                                time.sleep(.01)
                                if cancelling and i == 3:
                                    cancel.set()
                                try:
                                    server.sendall(b" ")
                                except OSError:
                                    break

                    writer = threading.Thread(target=dribble)
                    writer.start()
                    start = time.monotonic()
                    try:
                        with self.assertRaises(CancelledError if cancelling else TimeoutError):
                            request = SimpleNamespace(selector="/files", full_url="socketpair",
                                                      header_items=lambda: [])
                            file_response(conn, request,
                                          start + (2 if cancelling else .1), cancel)
                        self.assertLess(time.monotonic() - start, .8)
                        self.assertEqual(client.fileno(), -1)
                    finally:
                        writer.join()

    def test_blocked_connect_obeys_cancellation_and_deadline(self):
        import errno
        from http.client import HTTPConnection
        import time
        from unittest.mock import patch
        from smoke import UnixConnection, file_response

        for unix in (False, True):
            for cancelling in (False, True):
                with self.subTest(unix=unix, cancelling=cancelling), \
                        patch("smoke.socket.socket") as create, \
                        patch("smoke.selectors.DefaultSelector") as selector:
                    conn = (UnixConnection("localhost", unix_path="/unused") if unix
                            else HTTPConnection("127.0.0.1"))
                    sock = create.return_value
                    sock.connect_ex.return_value = errno.EINPROGRESS
                    cancel = threading.Event()

                    def pending(seconds):
                        self.assertLessEqual(seconds, .025)
                        if cancelling:
                            cancel.set()
                        time.sleep(seconds)
                        return []

                    selector.return_value.__enter__.return_value.select.side_effect = pending
                    start = time.monotonic()
                    with self.assertRaises(CancelledError if cancelling else TimeoutError):
                        file_response(conn, None, start + (2 if cancelling else .08), cancel)
                    self.assertLess(time.monotonic()-start, .8)
                    sock.setblocking.assert_called_once_with(False)
                    sock.close.assert_called_once()
                    sock.dup.assert_not_called()
