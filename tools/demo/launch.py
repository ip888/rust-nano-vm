"""Render a guest-only launcher from a trusted local Docker image config."""
import json
import re
import shlex
import sys


def launcher(image):
    if (image["Os"], image["Architecture"]) != ("linux", "amd64"):
        raise ValueError("expected a linux/amd64 image")
    cfg = image["Config"]
    if cfg.get("User") not in (None, "", "0", "root") or cfg.get("Volumes"):
        raise ValueError("USER remapping and volumes are unsupported")
    argv = (cfg.get("Entrypoint") or []) + (cfg.get("Cmd") or [])
    if not argv or not argv[0] or argv[0].startswith("-"):
        raise ValueError("expected an executable ENTRYPOINT or CMD")
    workdir = cfg.get("WorkingDir") or "/"
    if not workdir.startswith("/"):
        raise ValueError("WORKDIR must be absolute")
    lines = ["set -e"]
    for entry in cfg.get("Env") or []:
        name, separator, value = entry.partition("=")
        if not separator or not re.fullmatch("[a-zA-Z_][a-zA-Z_0-9]*", name):
            raise ValueError("invalid environment variable")
        lines.append(f"export {name}={shlex.quote(value)}")
    lines.extend(["cd " + shlex.quote(workdir), "exec " + shlex.join(argv)])
    return "\n".join(lines)


if __name__ == "__main__":
    print(launcher(json.load(sys.stdin)[0]))
