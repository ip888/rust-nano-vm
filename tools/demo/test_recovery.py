from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import Mock, patch

from recovery import exercise, write


class RecoveryTest(TestCase):
    def test_write_checks_length_and_contents(self):
        for responses in [[{"bytes": 0}], [{"bytes": 1}, {"content": [66]}]]:
            with self.assertRaisesRegex(RuntimeError, "persist"):
                write(Mock(side_effect=responses), 1, b"A")

    def simulate(self, leaked=False, wrong_worker=False):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            ipc = root / "separate-ipc"
            ipc.mkdir()
            (root / "server.log").write_bytes(b"span=restore phase=end total_us=12\n" * 2)
            def publish(_delay):
                with (root / "server.log").open("ab") as stream:
                    stream.write(b"warm slot published snapshot=1 vm=4\n")

            forks = iter((3, 5 if wrong_worker else 4))
            files = {}

            def api(path, method="GET", body=None):
                if path in ("/vms", "/snapshots"):
                    return {path[1:]: []}
                if path == "/vms/1/snapshot":
                    files[3] = files[4] = files[1]
                    return {"id": 1}
                if path == "/snapshots/1/fork":
                    child = next(forks)
                    if child != 3:
                        self.assertIn(b"warm slot published", (root / "server.log").read_bytes())
                    return {"vm": {"id": child}}
                if method == "DELETE":
                    if path == "/vms/1":
                        (ipc / "vm-2.sock").touch()
                    elif path == "/vms/3":
                        (ipc / "vm-4.sock").touch()
                        if leaked:
                            files[4] = files[3]
                    elif path == "/snapshots/1":
                        (ipc / "vm-2.sock").unlink()
                    elif path == "/vms/4":
                        (ipc / "vm-4.sock").unlink()
                    return
                vm = int(path.split("/")[2])
                if method == "POST":
                    files[vm] = body["content"]
                    return {"bytes": len(files[vm])}
                return {"content": [vm] if path.endswith("fork_id") else files[vm]}

            with patch("recovery.launch", return_value=(1, {"requests_served": 1})), \
                    patch("recovery.time.sleep", side_effect=publish), \
                    patch("recovery.sync_clock"), \
                    patch("recovery.probe", return_value={"requests_served": 2}):
                exercise(api, "python", 384, root, ipc)

    def test_detects_cross_guest_write_and_pool_miss(self):
        self.simulate()
        with self.assertRaisesRegex(RuntimeError, "inherited"):
            self.simulate(leaked=True)
        with self.assertRaisesRegex(RuntimeError, "missed"):
            self.simulate(wrong_worker=True)
