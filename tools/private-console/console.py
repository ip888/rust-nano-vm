"""One private operator, one real KVM trial. No public bind or arbitrary commands."""
import argparse
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import re
import secrets
import signal
import socket
import sys
import time

from preset import Trial

HERE = Path(__file__).resolve().parent
STATIC = {"/": ("index.html", "text/html"), "/style.css": ("style.css", "text/css"),
          "/app.js": ("app.js", "text/javascript")}
POLICY = ("default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; "
          "frame-ancestors 'none'; form-action 'none'; base-uri 'none'")


class Access:
    """A one-use operator code issues credentials for one window only."""
    def __init__(self, trial):
        self.trial = trial
        self.code = secrets.token_hex(32)
        self.session = self.csrf = self.request = None
        self.deadline = time.monotonic() + 120
        self.idle = self.deadline

    def expired(self):
        return time.monotonic() >= min(self.deadline, self.idle)

    def post(self, path, token, csrf, request):
        if self.expired():
            return 410, {}
        if path == "/claim" and self.code and secrets.compare_digest(self.code, token):
            self.code = None
            self.session, self.csrf = secrets.token_hex(32), secrets.token_hex(32)
            self.idle = time.monotonic() + 30
            return 200, dict(session=self.session, csrf=self.csrf)
        if not self.session or not secrets.compare_digest(token, self.session) or not secrets.compare_digest(csrf, self.csrf):
            return 403, {}
        if path == "/run/rust":
            if not re.fullmatch("[0-9a-f]{32}", request):
                return 400, {}
            if self.request and self.request != request:
                return 409, {}
            if not self.request:
                self.request = request
                self.trial.start()
        elif path == "/stop":
            self.trial.cancel.set()
            self.session = self.csrf = None
            self.deadline = 0
            return 202, {}
        elif path != "/status":
            return 404, {}
        self.idle = time.monotonic() + 30
        return 200, self.trial.status()


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass  # Never log operator credentials or query strings.

    def reply(self, code, body=b"{}", mime="application/json"):
        self.send_response(code)
        for key, val in (("Content-Type", mime + "; charset=utf-8"), ("Cache-Control", "no-store"),
                         ("Content-Length", str(len(body))), ("Content-Security-Policy", POLICY),
                         ("X-Content-Type-Options", "nosniff"), ("Referrer-Policy", "no-referrer"),
                         ("Cross-Origin-Resource-Policy", "same-origin"), ("Connection", "close")):
            self.send_header(key, val)
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.headers.get_all("Host") != [self.server.host] or self.path not in STATIC:
            return self.reply(404)
        name, mime = STATIC[self.path]
        self.reply(200, (HERE / name).read_bytes(), mime)

    def do_POST(self):
        h = self.headers
        if (h.get_all("Host") != [self.server.host] or h.get_all("Origin") != ["http://" + self.server.host]
                or "Transfer-Encoding" in h or h.get_all("Content-Length") != ["0"]):
            return self.reply(403)
        values = []
        for key in ("Authorization", "X-CSRF", "Idempotency-Key"):
            value = h.get(key, "")
            if len(h.get_all(key, [])) > 1 or not value.isascii() or len(value) > 80:
                return self.reply(400)
            values.append(value)
        if not values[0].startswith("Bearer "):
            return self.reply(403)
        status, payload = self.server.access.post(self.path, values[0][7:], *values[1:])
        self.reply(status, json.dumps(payload).encode())


class Local(HTTPServer):
    def __init__(self, trial):
        super().__init__(("127.0.0.1", 0), Handler)
        self.host = "127.0.0.1:%d" % self.server_port
        self.access = Access(trial)
        self.timeout = 0.25

    def get_request(self):
        conn, addr = super().get_request()
        conn.settimeout(2)
        return conn, addr

    def handle_error(self, request, client_address):
        self.access.deadline = 0  # Fail closed on disconnect or parse failure.


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("bundle", type=Path, help="verified unpacked rc2 directory after local setup")
    args = cli.parse_args()
    if os.geteuid() == 0 or not sys.stdout.isatty():
        cli.error("use a private terminal as an unprivileged operator")
    os.umask(0o077)
    trial = Trial(args.bundle)
    with socket.socket(socket.AF_UNIX) as lease, Local(trial) as server:
        lease.bind(b"\0nanovm-private-rust-console-v1")
        def stop(*_):
            server.access.deadline = 0
            trial.cancel.set()
        for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
            signal.signal(sig, stop)
        print(f"Open http://{server.host}/ in a private browser window.")
        print("One-use operator code", server.access.code, flush=True)
        try:
            while not server.access.expired():
                server.handle_request()
        finally:
            trial.close()
    result = trial.status()
    print(json.dumps(result))
    return 0 if result["cleaned"] or result["phase"] == "idle" else 1


if __name__ == "__main__":
    sys.exit(main())
