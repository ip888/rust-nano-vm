import unittest
from unittest.mock import patch

import lease_proof


class Cleanup(unittest.TestCase):
    @patch("lease_proof.time.sleep")
    @patch("lease_proof.time.monotonic", side_effect=[0, 1, 1, 2, 3, 4, 13])
    @patch("lease_proof.docker")
    def test_late_container(self, docker, clock, sleep):
        receipt = "a" * 64
        docker.side_effect = ["", receipt+" created", "", receipt+" running", "",
                              receipt+" exited", "", ""]
        lease_proof.cleanup("test", False)
        self.assertEqual(docker.call_args_list[2].args, ("container", "rm", receipt))
        self.assertEqual(docker.call_args_list[4].args, ("stop", "--time=2", receipt))
        self.assertEqual(docker.call_args_list[6].args, ("container", "rm", receipt))
        self.assertIn("label=test", docker.call_args_list[-1].args)

    @patch("lease_proof.time.monotonic", side_effect=[0, 13])
    @patch("lease_proof.docker", return_value="b"*64+" running")
    def test_unconfirmed(self, docker, clock):
        with self.assertRaises(RuntimeError):
            lease_proof.cleanup("test", True)
