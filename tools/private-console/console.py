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
import threading

from preset import CapacityError, JOBS, Trial, capacity, marker

PRESETS = {"/run/rust": 3, "/run/smoke": 1, "/run/pair": 2}
from xml.etree import ElementTree as ET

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
        self.session = self.csrf = None
        self.requests = {}
        self.limit = 0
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
        if path in PRESETS or path in ("/run/rust/2", "/run/rust/3"):
            if not re.fullmatch("[0-9a-f]{32}", request):
                return 400, {}
            if path in self.requests:
                if self.requests[path] != request:
                    return 409, {}
                return 200, self.trial.status()
            if request in self.requests.values():
                return 409, {}
            if path in PRESETS:
                if self.requests:
                    return 409, {}
                self.limit = PRESETS[path]
                self.trial.start(self.limit)
            else:
                state = self.trial.status()
                expected = int(path[-1]) - 1
                if (expected >= self.limit or len(self.requests) != expected or state["phase"] != "waiting"
                        or len(state["workers"]) != expected):
                    return 409, {}
                self.trial.permit.set()
            self.requests[path] = request
        elif path == "/stop":
            self.trial.cancel.set()
            self.session = self.csrf = None
            self.deadline = 0
            return 202, {}
        elif path != "/status":
            return 404, {}
        self.idle = time.monotonic() + 30
        state = self.trial.status()
        try:
            room = capacity()
            slots = int(state["phase"] == "idle" and not self.requests and not marker().exists())
            health = dict(slots=slots, **room)
        except CapacityError as error:
            health = dict(slots=0)
            if str(error) in ("ram", "swap", "pressure", "disk"):
                health["reason"] = str(error)
        except (OSError, ValueError, IndexError, StopIteration):
            health = dict(slots=0)
        return 200, dict(state, capacity=health)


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
        self.active = None

    def watch(self, done):
        while not done.wait(0.1):
            if self.access.expired():
                self.access.trial.cancel.set()
                conn = self.active
                if conn:
                    try:
                        conn.shutdown(socket.SHUT_RDWR)
                    except OSError:
                        pass

    def serve_trial(self):
        done = threading.Event()
        watcher = threading.Thread(target=self.watch, args=(done,))
        watcher.start()
        try:
            while not self.access.expired():
                self.handle_request()
        finally:
            done.set()
            watcher.join()
            self.access.trial.close()

    def get_request(self):
        conn, addr = super().get_request()
        self.active = conn
        conn.settimeout(2)
        return conn, addr

    def handle_error(self, request, client_address):
        self.access.deadline = 0  # Fail closed on disconnect or parse failure.


def exit_code(result):
    return 0 if (result["phase"] == "idle" or
                 (result["cleaned"] and result["phase"] in ("complete", "cancelled"))) else 1


def junit(report):
    """Emit only bounded, locally constructed labels, counts and times."""
    complete = report["phase"] == "complete" and report["cleaned"]
    suite = ET.Element("testsuite", name="nanovm.warmseed", tests=str(len(JOBS) + 1),
                       failures=str(int(not complete)), skipped=str(len(JOBS) - len(report["workers"])),
                       time=f'{report.get("elapsed_us", 0) / 1e6:.6f}')
    for index, job in enumerate(JOBS):
        case = ET.SubElement(suite, "testcase", name=job, classname="private.counter")
        if index >= len(report["workers"]):
            ET.SubElement(case, "skipped", message="no verified result")
        else:
            case.set("time", f'{report["workers"][index]["result_us"] / 1e6:.6f}')
    lifecycle = ET.SubElement(suite, "testcase", name="lifecycle", classname="private.counter")
    if not complete:
        ET.SubElement(lifecycle, "failure", message=report["phase"])
    return ET.tostring(suite, encoding="unicode")


def batch_run(trial, fmt):
    # Synchronous and bounded. No HTTP server, user input or concurrent guest launch.
    for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, lambda *_: trial.cancel.set())
    trial.run(batch=True)
    report = trial.status()
    if trial.cancel.is_set() and report["phase"] == "complete":
        report["phase"] = "cancelled"
    print(junit(report) if fmt == "junit" else json.dumps(report))
    return 0 if report["phase"] == "complete" and report["cleaned"] else 1


def main():
    cli = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    cli.add_argument("--ci", choices=("json", "junit"), help="run a single bounded suite without HTTP")
    cli.add_argument("bundle", type=Path, help="verified unpacked rc2 directory after local setup")
    args = cli.parse_args()
    if os.geteuid() == 0 or (not args.ci and not sys.stdout.isatty()):
        cli.error("use a private terminal as an unprivileged operator")
    os.umask(0o077)
    trial = Trial(args.bundle)
    with socket.socket(socket.AF_UNIX) as lease:
        lease.bind(b"\0nanovm-private-rust-console-v1")
        if os.path.lexists(marker()):
            cli.error(f"unconfirmed stop at {marker()}. Inspect the unit and verify cleanup per README.")

        if args.ci:
            return batch_run(trial, args.ci)
        with Local(trial) as server:
            return serve(server, trial)


def serve(server, trial):
    def stop(*_):
        server.access.deadline = 0
        trial.cancel.set()
    for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, stop)
    print(f"Open http://{server.host}/ in a private browser window.")
    print("One-use operator code", server.access.code, flush=True)
    server.serve_trial()
    result = trial.status()
    print(json.dumps(result))
    if result["phase"] == "blocked":
        print("Check bundle, host capacity and the unit marker per README.", file=sys.stderr)
    return exit_code(result)


if __name__ == "__main__":
    sys.exit(main())
