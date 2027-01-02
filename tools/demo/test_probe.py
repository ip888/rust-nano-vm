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
            with self.assertRaises(HTTPError):
                wait_file(api, 7, "/tmp/result", 3)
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
