"""Exercise the verification logic without needing a KVM host in CI."""
import time
import unittest
from unittest.mock import patch
from urllib.error import HTTPError
from urllib.parse import parse_qs

from petclinic import exercise


class PetclinicTest(unittest.TestCase):
    def trial(self, *, stale=False, repeated=False, shared=False, failures=None):
        cities = {1: "Madison"}

        def api(path, method="GET", body=None, **options):
            if path == "/vms":
                if method == "POST":
                    self.assertEqual(body["memory_mib"], 2048)
                    return {"id": 1}
                return {"vms": [{"id": i} for i in cities]}
            if path == "/vms/1/start":
                return
            if path == "/vms/1/snapshot":
                self.assertEqual(cities[1], "NanoSeed")
                return {"id": 42}
            if path == "/snapshots/42/fork":
                child = len(cities) + 1
                cities[child] = "NanoSeed"
                return {"vm": {"id": child}}
            vm = int(path.split("/")[2])
            if path.endswith("/exec"):
                if failures:
                    raise failures.pop(0)
                return {"exit_code": 0, "stdout": str(int(time.time()))}
            if "/files?" in path:
                identity = b"constant" if repeated else str(vm).encode()
                if stale and path.endswith("fork_hook_done"):
                    identity = b"stale"
                return {"content": list(identity)}
            if path.endswith("nanovm-ready"):
                self.assertFalse(failures)
                return b"ready"
            if path.endswith("/8080"):
                return b"PetClinic"
            if path.endswith("/edit"):
                city = parse_qs(body.decode())["city"][0]
                for target in cities if shared else [vm]:
                    cities[target] = city
                raise HTTPError(path, 302, "redirect", {}, None)
            self.assertTrue(path.endswith("/owners/1"))
            return f"George Franklin >{cities[vm]}<".encode()

        exercise(api, "petclinic", 2048)
        return list(cities.values())

    def test_all_copies_retain_their_own_changes(self):
        self.assertEqual(self.trial(), ["NanoSeed", "NanoFork1", "NanoFork2", "NanoFork3"])

    def test_stale_or_repeated_ack_fails(self):
        for mode in ("stale", "repeated"):
            with self.subTest(mode=mode), self.assertRaisesRegex(RuntimeError, "acknowledgment"):
                self.trial(**{mode: True})

    def test_shared_state_fails(self):
        with self.assertRaisesRegex(RuntimeError, "H2 row"):
            self.trial(shared=True)

    @patch("petclinic.time.sleep")
    def test_clock_retries_before_any_probe(self, sleep):
        failures = [HTTPError("", 500, "agent not ready", {}, None), TimeoutError()]
        self.trial(failures=failures)
        self.assertEqual(sleep.call_count, 2)

    def test_clock_does_not_retry_auth_or_run_past_startup(self):
        with self.assertRaises(HTTPError):
            self.trial(failures=[HTTPError("", 403, "denied", {}, None)])
        with patch("petclinic.time.monotonic", side_effect=[0, 0, 241]):
            with self.assertRaisesRegex(RuntimeError, "clock deadline"):
                self.trial(failures=[TimeoutError()])
