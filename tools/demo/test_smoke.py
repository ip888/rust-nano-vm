import os
import select
import signal
import subprocess
import sys
import unittest

from pathlib import Path

from smoke import ipc_directory, shutdown


class SocketDirectoryTests(unittest.TestCase):
    @unittest.skipUnless(sys.platform == "linux", "Linux socket limit")
    def test_boundary(self):
        suffix = "/ipc/vm-18446744073709551615.sock"
        for size in (107, 108):
            root = Path("/" + "a" * (size - 1 - len(suffix)))
            with ipc_directory(root) as ipc:
                self.assertEqual(ipc == root / "ipc", size == 107)

    def test_normal_output_layout_is_unchanged(self):
        with ipc_directory(Path("/var/tmp/test")) as ipc:
            self.assertEqual(ipc, Path("/var/tmp/test/ipc"))

    @unittest.skipUnless(sys.platform == "linux", "Linux socket limit")
    def test_long_or_multibyte_paths_are_private_and_cleaned_on_failure(self):
        for name in ("d" * 98, "é" * 48):
            with self.assertRaisesRegex(RuntimeError, "abort"):
                with ipc_directory(Path("/var/tmp") / name) as ipc:
                    self.assertLess(len(os.fsencode(ipc / "vm-18446744073709551615.sock")), 108)
                    self.assertEqual(ipc.stat().st_mode & 0o777, 0o700)
                    raise RuntimeError("abort")
            self.assertFalse(ipc.exists())


class ShutdownTests(unittest.TestCase):
    def test_stalled_private_server_is_reaped_and_fails_trial(self):
        script = ("import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); "
                  "print('ready', flush=True); time.sleep(10)")
        child = subprocess.Popen([sys.executable, "-c", script],
                                 stdout=subprocess.PIPE, start_new_session=True)
        try:
            self.assertEqual(child.stdout.readline(), b"ready\n")
            self.assertEqual(os.getpgid(child.pid), child.pid)
            with self.assertRaisesRegex(RuntimeError, "shutdown deadline"):
                shutdown(child, grace=0.1)
            self.assertEqual(child.returncode, -signal.SIGKILL)
        finally:
            child.kill()
            child.wait(timeout=5)
            child.stdout.close()

    def test_clean_exit_without_workers_succeeds(self):
        with subprocess.Popen([sys.executable, "-c", "pass"], start_new_session=True) as server:
            self.assertEqual(server.wait(timeout=5), 0)
            shutdown(server)

    def test_exited_server_does_not_leave_a_worker_holding_the_pipe(self):
        for code in (0, 7):
            with self.subTest(code=code):
                self.check_worker_cleanup(code)

    def check_worker_cleanup(self, code):
        # Only the worker still holds stdout after the session leader exits.
        script = ("import os, time\n"
                  f"if os.fork(): os._exit({code})\n"
                  "time.sleep(15)\n")
        with subprocess.Popen([sys.executable, "-c", script], stdout=subprocess.PIPE,
                              start_new_session=True) as server:
            try:
                self.assertEqual(server.wait(timeout=5), code)
                self.assertFalse(select.select([server.stdout], [], [], 0)[0])
                with self.assertRaisesRegex(RuntimeError, "server failed" if code else "left workers"):
                    shutdown(server)
                self.assertTrue(select.select([server.stdout], [], [], 2)[0])
                self.assertEqual(server.stdout.read(1), b"")
            finally:
                try:
                    os.killpg(server.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
