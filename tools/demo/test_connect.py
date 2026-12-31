import unittest
from unittest.mock import patch

import connect


class Client(unittest.TestCase):
    def test_explicit_transport(self):
        args, cwd = connect.command("dev@lab.example", "/home/dev/rc2", False)
        self.assertIsNone(cwd)
        self.assertIn("-oStrictHostKeyChecking=yes", args)
        self.assertIn("-oBatchMode=yes", args)
        self.assertIn("-oClearAllForwardings=yes", args)
        self.assertEqual(args[-2], "dev@lab.example")
        self.assertEqual(args[-1], "cd '/home/dev/rc2' && exec /usr/bin/timeout -k 15s 120s ./nanovm local session")
        with patch("platform.system", return_value="Windows"), self.assertRaises(ValueError):
            connect.command(None, "/home/dev/rc2", True)

    def test_bad_inputs(self):
        for host in ("root@lab", "-opt", "dev@a:2", "a@x y", "a@b\n", "a@b;"):
            with self.assertRaises(ValueError):
                connect.command(host, "/home/dev", True)
        for folder in ("app", "/../tmp", "/tmp/./app", "/bad'path", "/test;cmd", "/$home"):
            with self.assertRaises(ValueError):
                connect.command("dev@lab", folder, True)

    @patch("connect.subprocess.Popen")
    def test_interrupted_exchange(self, popen):
        child = popen.return_value.__enter__.return_value
        child.stdout.read.side_effect = KeyboardInterrupt
        child.poll.return_value = None
        with self.assertRaises(KeyboardInterrupt):
            connect.exchange(["engine"], None, b"prepare\n")
        child.terminate.assert_called_once()
        child.wait.assert_called_once_with(20)
        child.kill.assert_not_called()

    def test_output(self):
        connect.validate([dict(event="doctor", busybox_installed=True, cpus=2)], None)
        child = dict(fork_id="a", counter=1, fixture="WarmSeed",
                     fork_api_us=10, ready_us=20, result_us=30)
        rows = [dict(event="prepare", cpus=2, memory_mib=192),
                dict(event="snapshot", parent_ready_us=100, snapshot_us=20),
                dict(event="scale", workers=2, results=[child, dict(child, fork_id="b")]),
                dict(event="status", guests=0, snapshots=1, forks=2), dict(event="stop", cleaned=True)]
        connect.validate(rows, 2)
        for invalid in (rows[:-1], [dict(rows[0], backend="simulation"), *rows[1:]],
                        [*rows[:-1], dict(event="stop", cleaned=False)]):
            with self.assertRaises(ValueError):
                connect.validate(invalid, 2)
        for change in (dict(counter=True), dict(ready_us=31), dict(result_us=1.5),
                       dict(fork_id="bad id"), dict(fork_api_us=-1)):
            with self.assertRaises(ValueError):
                connect.validate([*rows[:2], dict(rows[2], results=[dict(child, **change),
                                  dict(child, fork_id="b")]), *rows[3:]], 2)
        with self.assertRaises(ValueError):
            connect.validate([*rows[:3], dict(rows[3], guests=False), rows[4]], 2)
        rows[2]["results"][1] = child
        with self.assertRaises(ValueError):
            connect.validate(rows, 2)
