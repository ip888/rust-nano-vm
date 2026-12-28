import shlex
import unittest

from launch import launcher


class ImageConfigTests(unittest.TestCase):
    def image(self, **changes):
        cfg = {"User": "nobody", "Cmd": ["python3", "-u", "app.py"], "WorkingDir": "/app"}
        return {"Os": "linux", "Architecture": "amd64", "Config": cfg | changes}

    def test_entrypoint_and_arguments_remain_separate(self):
        args = ["node", "a b", "", "x'y", "$(touch marker)", "a;b"]
        output = launcher(self.image(Entrypoint=["docker-entrypoint.sh"], Cmd=args))
        self.assertEqual(shlex.split(output.splitlines()[-1]),
                         ["exec", "docker-entrypoint.sh", *args])

    def test_environment_and_workdir_quoting(self):
        lines = launcher(self.image(Env=["K=a=b c"], WorkingDir="/a b")).splitlines()
        self.assertEqual(shlex.split(lines[1]), ["export", "K=a=b c"])
        self.assertEqual(shlex.split(lines[2]), ["cd", "/a b"])

    def test_reject_incompatible_configs(self):
        for changes in ({"Cmd": []}, {"Cmd": ["-bad"]}, {"User": "1001"}, {"User": ""}, {"User": "root"},
                        {"WorkingDir": "relative"}, {"Env": ["invalid"]},
                        {"Volumes": {"/data": {}}}, {"Env": ["x;id=1"]}):
            with self.subTest(changes), self.assertRaises(ValueError):
                launcher(self.image(**changes))
        with self.assertRaises(ValueError):
            launcher(self.image() | {"Architecture": "arm64"})
