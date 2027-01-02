"""Local session metadata and ownership tests without starting guests."""
import stat
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

if sys.platform == "linux":
    import managed


@unittest.skipUnless(sys.platform == "linux", "Linux package")
class Ownership(unittest.TestCase):
    def setUp(self):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        self.root = Path(d.name)

    def test_marker_binds_directory(self):
        a, b = self.root/"a"/"sample", self.root/"b"/"sample"
        for name in (a, b):
            name.mkdir(parents=True)
        self.assertNotEqual(managed.marker(a, "sid"), managed.marker(b, "sid"))

    def test_lock_and_state(self):
        app = self.root/"sample"
        managed.directory(app)
        with managed.lock(app) as owner, managed.lock(app) as other:
            self.assertIsNotNone(owner)
            self.assertIsNone(other)
            managed.save(app, dict(reserved=256))
            self.assertEqual(managed.record(app), dict(reserved=256))
        with managed.lock(app) as fresh:
            self.assertIsNotNone(fresh)

    def test_peers_cannot_inflate_available_memory(self):
        app = self.root/"sample"
        managed.directory(app)
        with patch("managed.STATE", self.root):
            for cost in (-1, 0.5, 65537, False, None):
                managed.save(app, dict(reserved=cost))
                with self.assertRaisesRegex(RuntimeError, "reservation"):
                    managed.peers(None)
            managed.save(app, dict(reserved=256))
            self.assertEqual(managed.peers(None), 256)
            self.assertEqual(managed.peers(app), 0)
            managed.save(app, dict(changing=True, reserved=256))
            with self.assertRaises(managed.Busy):
                managed.peers(None)

    def test_symlink_and_unsafe_mode_rejected(self):
        alias = self.root/"alias"
        alias.symlink_to(self.root)
        with self.assertRaises(RuntimeError):
            managed.directory(alias)
        other = self.root/"open"
        other.mkdir()
        # Simulate group traversal without granting it on the test host.
        info = other.lstat()
        with patch.object(Path, "lstat") as metadata:
            metadata.return_value.st_uid = info.st_uid
            metadata.return_value.st_mode = stat.S_IFDIR | 0o710
            with self.assertRaises(RuntimeError):
                managed.directory(other)

    def test_contract_covers_manifest_settings(self):
        cfg = dict(memory_mib=192, guest_port=8080, ready_file="ready", fork_ack=True)
        for key, value in dict(memory_mib=512, guest_port=8081, ready_file="changed", fork_ack=False).items():
            self.assertNotEqual(managed.contract(cfg), managed.contract({**cfg, key: value}))

    def test_live_probe_replaces_cached_readiness(self):
        from unittest.mock import Mock
        s = Mock()
        s.api.return_value = dict(vms=[dict(id=1, state="running")])
        s.cfg = dict(fork_ack=False)
        s.sample = False
        s.ids = {b"new"}
        s.ready.return_value = "current"
        r = managed.Resident(s, self.root, dict(session="unique"))
        r.live = [(1, dict(fork_id="new", response_sha256="stale"), None)]
        with patch("managed.read", return_value=b"new"):
            self.assertEqual(r.status()["results"][0]["response_sha256"],
                             managed.proof(dict(ready="current"))["response_sha256"])
            s.ready.side_effect = RuntimeError("gone")
            with self.assertRaisesRegex(RuntimeError, "gone"):
                r.status()

    def test_reclaim_refuses_other_filesystems_and_live_controllers(self):
        import os
        with self.assertRaisesRegex(RuntimeError, "scope"):
            managed.reclaim_leaves(dict(parent=str(self.root), pid=14))
        scope = managed.controller_scope(os.getpid())
        with self.assertRaisesRegex(RuntimeError, "present"):
            managed.reclaim_leaves(scope)

    def test_resize_rejects_ambiguous_width_before_creating_state(self):
        import simple
        for number in ("0", "3", "-1", "65537"):
            args = simple.parser().parse_args(["scale", "demo", "--instances", number])
            with self.assertRaisesRegex(RuntimeError, "instances"):
                simple.validate(args)

    def test_failed_increment_and_client_disconnect_preserve_old_guest(self):
        import socket
        from unittest.mock import Mock
        s = Mock()
        s.gate.additional.return_value = dict(available_slots=3, next_mib=256)
        s.gate.status.return_value = dict(next_mib=300)
        s.gate.used = 256
        s.gate.budget = 1024
        s.cfg = dict(memory_mib=192)
        resident = managed.Resident(s, self.root, {})
        old = Mock()
        resident.live = [(1, {}, old)]
        resident.status = lambda: dict(ready=len(resident.live), admitted=len(resident.live),
                                       app="demo", session="original")
        restored = Mock()
        def add():
            if len(resident.live) == 2:
                state = managed.record(self.root)
                self.assertTrue(state["changing"])
                self.assertEqual(state["reserved"], 1200)
                raise RuntimeError("invalid acknowledgment")
            resident.live.append((2, {}, restored))
        resident.add = add
        client, server = socket.socketpair()
        with client, server, patch("managed.session.doctor"):
            code, report = resident.resize(server, 4, 2)
            self.assertEqual((code, report["ready"], report["requested"]), (1, 1, 4))
            restored.close.assert_called_once()
            old.close.assert_not_called()
            self.assertEqual(managed.record(self.root)["reserved"], 256)
            self.assertFalse(managed.record(self.root)["changing"])
            client.close()
            self.assertEqual(resident.resize(server, 2, 2)[0], 124)
            self.assertEqual(len(resident.live), 1)
            with self.assertRaises(RuntimeError):
                resident.resize(server, True, 1)
            code, report = resident.resize(server, 8, 1)
            self.assertEqual((code, report["ready"], report["reason"]), (75, 1, "workers"))

    def test_failed_delete_holds_reservation(self):
        from unittest.mock import Mock
        s, claim = Mock(), Mock()
        s.api.side_effect = TimeoutError()
        r = managed.Resident(s, self.root, {})
        r.live = [(12, {}, claim)]
        with self.assertRaises(TimeoutError):
            r.remove()
        self.assertEqual(len(r.live), 1)
        claim.close.assert_not_called()

    def test_additional_accounts_for_live_budget_and_peak_growth(self):
        from admission import Admission, Host, Busy
        from unittest.mock import Mock
        import threading
        import time
        s = Mock()
        s.gate = Admission({"local": 192}, 4, 512, lambda: Host(4096, 8192, 8192, 0, 0))
        r = managed.Resident(s, self.root, {})
        def worker(cancel, retain):
            s.gate.observe("local", 220)
            retain(42, {})
        s.worker = worker
        with s.gate.reserve("local", time.monotonic()+5, threading.Event()):
            self.assertFalse(s.gate.additional("local", 2)["retryable"])
            with self.assertRaises(Busy):
                r.add()
            self.assertEqual(s.gate.used, 568)
            r.remove()
            self.assertEqual(s.gate.used, 284)
        self.assertEqual(s.gate.used, 0)

    def test_once_shares_the_same_package_locks(self):
        import simple
        args = simple.parser().parse_args(["run", "sample", "--once"])
        with patch("managed.STATE", self.root):
            with managed.transient(args):
                with self.assertRaisesRegex(RuntimeError, "active"):
                    with managed.transient(args):
                        self.fail("nested launch")
            managed.save(self.root/"sample", dict(reserved=256))
            with self.assertRaisesRegex(RuntimeError, "in use"):
                with managed.transient(args):
                    self.fail("duplicate guest")
