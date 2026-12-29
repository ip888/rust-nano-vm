import os
import select
import signal
import subprocess
import sys
import unittest

from smoke import shutdown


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

    def test_exited_server_does_not_leave_a_worker_holding_the_pipe(self):
        # Only the worker still holds stdout after the session leader exits.
        script = ("import os, time\n"
                  "if os.fork(): os._exit(7)\n"
                  "time.sleep(15)\n")
        with subprocess.Popen([sys.executable, "-c", script], stdout=subprocess.PIPE,
                              start_new_session=True) as server:
            try:
                self.assertEqual(server.wait(timeout=5), 7)
                self.assertFalse(select.select([server.stdout], [], [], 0)[0])
                with self.assertRaisesRegex(RuntimeError, "server failed"):
                    shutdown(server)
                self.assertTrue(select.select([server.stdout], [], [], 2)[0])
                self.assertEqual(server.stdout.read(1), b"")
            finally:
                try:
                    os.killpg(server.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
