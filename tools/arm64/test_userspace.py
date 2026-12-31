import unittest

from userspace import BUILTIN, MODULAR, check_config, check_pong


class Userspace(unittest.TestCase):
    def test_kernel_config(self):
        lines = [f"CONFIG_{name}=y" for name in BUILTIN] + [f"CONFIG_{name}=m" for name in MODULAR]
        config = "\n".join(lines)
        check_config(config)
        for setting in lines:
            with self.subTest(setting=setting), self.assertRaisesRegex(ValueError, "missing"):
                check_config(config.replace(setting, "#" + setting))

    def test_agent_reply(self):
        reply = b'{"version":1,"id":7,"result":{"Ok":{"kind":"pong"}}}'
        check_pong(reply)
        for bad in (reply.replace(b"pong", b"ack"), reply.replace(b"7", b"1"),
                    reply.replace(b"1", b"true"), reply + reply):
            with self.assertRaises(ValueError):
                check_pong(bad)
