import os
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
