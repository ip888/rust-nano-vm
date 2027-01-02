"""Portable tests exercise the command loop with a fake fleet, never KVM."""
import io
import json
from pathlib import Path
import ssl
import tempfile
import unittest
from urllib.error import HTTPError
from urllib.parse import parse_qs, urlsplit
from unittest.mock import patch

import local_setup
import session


class LocalTests(unittest.TestCase):
    def test_parser(self):
        cli = session.parser()
        self.assertEqual(cli.parse_args(["run"]).workers, 1)
        self.assertEqual(cli.parse_args(["run", "--binary", "./abc"]).binary, Path("abc"))
        self.assertIn("snapshot", cli.format_help())
        for argv in (["run", "--workers", "10"], ["run", "--manifest", "m", "--binary", "b"]):
            with patch("sys.stderr", io.StringIO()), self.assertRaises(SystemExit):
                cli.parse_args(argv)
        for invalid in ("", "scale 1", "scale --workers 0", "scale --workers 10", "stop x"):
            with self.assertRaises(ValueError):
                session.parse_step(invalid)

    def test_setup_requires_verified_tls_and_no_redirect(self):
        with tempfile.TemporaryDirectory() as tmp, patch("local_setup.build_opener") as build:
            client = build.return_value
            client.open.return_value.__enter__.return_value.status = 302
            with self.assertRaisesRegex(ValueError, "download"):
                local_setup.setup(Path(tmp) / "tool")
            redirect, tls = build.call_args.args
            self.assertIsNone(redirect.redirect_request(None, None, 302, "", {}, "http://other/"))
            self.assertTrue(tls._context.check_hostname)
            self.assertEqual(tls._context.verify_mode, ssl.CERT_REQUIRED)
            self.assertTrue(client.open.call_args.args[0].startswith("https://deb.debian.org/"))

    def test_setup_rejects_changed_bytes(self):
        with self.assertRaisesRegex(ValueError, "checksum"):
            local_setup.extract(b"tampered")
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "busybox"
            path.write_text("unrelated")
            with self.assertRaisesRegex(ValueError, "fresh extraction"):
                local_setup.setup(path)
            self.assertEqual(path.read_text(), "unrelated")

    def test_order_and_limits(self):
        s = session.Session(None, {}, False, None, 0)
        with self.assertRaisesRegex(RuntimeError, "snapshot before"):
            s.scale(1)
        with patch("os.sched_getaffinity", return_value={1}), self.assertRaisesRegex(RuntimeError, "CPUs"):
            session.doctor(None, 192, 2)

    def test_fork_failure_still_deletes_guest(self):
        deleted = []

        def api(path, method="GET", body=None, **kw):
            if path.endswith("/fork"):
                return {"vm": {"id": 9}}
            if method == "DELETE":
                deleted.append(path)
                return
            raise RuntimeError("read failed")

        s = session.Session(api, {"memory_mib": 192}, False, None, 0)
        s.snapshot = 42
        with patch("session.doctor"), patch("session.headroom"), patch("session.oom_count", return_value=0):
            with self.assertRaisesRegex(RuntimeError, "read failed"):
                s.scale(1)
        self.assertEqual(deleted, ["/vms/9"])

    def test_invalid_parent_probe_cannot_be_snapshotted(self):
        for bad, error, message in [(b"x"*4097, RuntimeError, "4096"), (b"\xff", ValueError, "UTF-8")]:
            def api(path, method="GET", body=None, **kw):
                if path.endswith("/snapshot"):
                    self.fail("invalid readiness allowed a snapshot")
                return bad if kw.get("raw_http") else {"id": 1}

            s = session.Session(api, {"memory_mib": 192, "guest_port": 8080}, False, None, 0)
            with patch("session.headroom"), patch("session.oom_count", return_value=0), \
                    patch("session.sync_clock"), self.assertRaisesRegex(error, message):
                s.capture()

    def test_server_failure_points_to_available_diagnostics(self):
        with patch("session.doctor"), patch("session.oom_count"), \
                patch("session.prepare", return_value={"memory_mib": 192}), \
                patch("session.run_private", side_effect=RuntimeError("server failed, inspect server.log")), \
                self.assertRaisesRegex(RuntimeError, "checksums") as caught:
            session.run(session.parser().parse_args(["run"]), Path("/tmp"))
        self.assertNotIn("server.log", str(caught.exception))

    def test_worker_io_error_stops_before_snapshot(self):
        calls = []

        def api(path, method="GET", body=None, **kwargs):
            calls.append(path)
            if path == "/vms":
                return {"id": 8}
            if "/files?" in path:
                self.assertIn("probe_v1=true", path)
                if len(calls) > 3:
                    self.fail("retried a genuine failure")
                raise HTTPError(path, 500, "I/O failure", {}, io.BytesIO(b"{}"))

        s = session.Session(api, {"memory_mib": 192, "ready_file": "ready"}, False, None, 0)
        with patch("session.headroom"), patch("session.oom_count", return_value=0), \
                patch("session.sync_clock"), self.assertRaises(HTTPError) as caught:
            s.capture()
        caught.exception.close()
        self.assertEqual(len(calls), 4)
        self.assertEqual(calls[-1], "/vms/8")
        self.assertIsNone(s.snapshot)

    def test_automatic_session(self):
        events = []
        deleted = []
        row = {"fixture": "WarmSeed", "count": 0, "seed": "a"*32, "nonce": "b"*32}

        def api(path, method="GET", body=None, **kw):
            if method == "DELETE":
                deleted.append(path)
                return
            if path.endswith("/exec"):
                return {"exit_code": 0}
            if path.endswith("/fork"):
                return {"vm": {"id": 5}}
            if path.endswith("/snapshot"):
                return {"id": 4}
            if path.startswith("/vms/5/files?"):
                contents = {"fork_id": "unique", "fork-ack": "unique", "ready": json.dumps(row),
                            "out1": json.dumps(dict(row, count=1, nonce="c"*32))}
                query = parse_qs(urlsplit(path).query)
                file = Path(query["path"][0]).name
                if file != "fork_id":
                    self.assertEqual(query["probe_v1"], ["true"])
                    self.assertIsNotNone(kw["cancel"])
                return {"content": list(contents[file].encode())}
            if path.startswith("/vms/1/files?"):
                return {"content": list(json.dumps(row).encode())}
            if path == "/vms":
                return {"id": 1} if method == "POST" else {"vms": []}
            if path == "/snapshots":
                return {"snapshots": [4]}
            if path not in ("/vms/1/start", "/vms/5/files"):
                self.fail(path)

        def fleet(config, memory, kind, callback, initial):
            callback(api, config.app, memory)

        with patch("session.doctor", return_value=2), patch("session.headroom"), \
                patch("session.oom_count", return_value=0), patch("session.sync_clock"), \
                patch("session.run_private", fleet), patch("session.prepare", return_value={
                    "memory_mib": 192, "ready_file": "ready", "fork_ack": True}), \
                patch("session.emit", side_effect=lambda event, **data: events.append((event, data))):
            session.run(session.parser().parse_args(["run"]), Path("/tmp"))
        self.assertEqual(deleted, ["/vms/1", "/vms/5"])
        self.assertEqual([event for event, _ in events], ["prepare", "snapshot", "scale", "status"])
        self.assertEqual(events[2][1]["results"][0]["counter"], 1)
        self.assertEqual(events[3][1], {"guests": 0, "snapshots": 1, "forks": 1})

    def test_profile_options(self):
        for args, hint in [
            (["--oci-layout", "image"], "both"),
            (["--runtime-dir", "libs"], "manifest"),
            (["--oci-layout", "image", "--oci-digest", "x"], "manifest"),
            (["--budget-mib", "-1"], "budget"),
        ]:
            request = session.parser().parse_args(["run", *args])
            with self.assertRaisesRegex(RuntimeError, hint):
                session.prepare(request, Path("/unused"))

    def test_budget_denies_scale_before_dispatch(self):
        gate = session.Admission({"local": 192}, 2, 256,
                                 lambda: session.Host(4096, 8192, 4096, 0, 0))
        s = session.Session(self.fail, {"memory_mib": 192}, False, None, 0, gate)
        s.snapshot = 1
        with patch("session.doctor"), self.assertRaises(session.Busy) as exc:
            s.scale(2)
        self.assertEqual(exc.exception.status["available_slots"], 1)
        self.assertEqual(exc.exception.status["reason"], "budget")
        self.assertFalse(exc.exception.status["retryable"])
        self.assertEqual(exc.exception.status["minimum_budget_mib"], 512)
        self.assertEqual(gate.used, 0)

    def test_session_capacity_respects_cpu_affinity(self):
        self.assertEqual([session.admission_width(n) for n in (1, 2, 3, 4, 8)], [1, 2, 2, 4, 4])

    def test_preflight_never_starts_server(self):
        for extra, minimum, slots in [([], 512, 2), (["--budget-mib", "256"], 512, 1)]:
            args = session.parser().parse_args(["run", "--workers", "2", "--check", *extra])
            with patch("session.oom_count", return_value=0), patch("session.doctor", return_value=2), \
                    patch("session.prepare", return_value={"memory_mib": 192}) as prepare, \
                    patch("session.Host.read", return_value=session.Host(4096, 8192, 4096, 0, 0)), \
                    patch("session.emit") as emit, patch("session.run_private") as start:
                if extra:
                    with self.assertRaises(session.Busy) as refusal:
                        session.run(args, Path("/unused"))
                    status = refusal.exception.status
                    self.assertFalse(status["retryable"])
                    self.assertEqual(status["reason"], "budget")
                else:
                    session.run(args, Path("/unused"))
                    status = emit.call_args.kwargs
                    self.assertEqual(status["status"], "READY")
                self.assertEqual(status["minimum_budget_mib"], minimum)
                self.assertEqual(status["available_slots"], slots)
                self.assertEqual(status["reserved_mib"], 0)
                prepare.assert_called_once()
                start.assert_not_called()

    def test_partial_capacity_reports_limiting_resource(self):
        for ram, disk, reason in [(1700, 4096, "ram"), (4096, 2200, "disk")]:
            gate = session.Admission({"local": 192}, 2, 512,
                                     lambda: session.Host(ram, 8192, disk, 0, 0))
            self.assertEqual(gate.status("local")["status"], "READY")
            status = gate.status("local", requested=2)
            self.assertEqual(status["available_slots"], 1)
            self.assertEqual(status["status"], "BUSY")
            self.assertEqual(status["reason"], reason)
            self.assertTrue(status["retryable"])
            self.assertGreater(status["retry_after_ms"], 0)
            self.assertEqual(gate.used, 0)
