"""Small HTTP service with an expensive start: it builds an indexed in-memory
SQLite catalogue before it can answer. Standard library only."""

import json
import os
import sqlite3
import time
from http.server import BaseHTTPRequestHandler, HTTPServer

ROWS = int(os.environ.get("ROWS", "300000"))

started = time.monotonic()
db = sqlite3.connect(":memory:")
db.execute("CREATE TABLE product (id INTEGER PRIMARY KEY, name TEXT, price INTEGER)")
db.executemany(
    "INSERT INTO product VALUES (?, ?, ?)",
    ((i, f"product-{i}", (i * 7919) % 100_000) for i in range(ROWS)),
)
db.execute("CREATE INDEX by_price ON product (price)")
startup_seconds = round(time.monotonic() - started, 2)
requests_served = 0


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        global requests_served
        requests_served += 1
        cheapest = db.execute(
            "SELECT name FROM product ORDER BY price, id LIMIT 1"
        ).fetchone()[0]
        body = json.dumps(
            {
                "app": "python",
                "rows_in_memory": ROWS,
                "startup_seconds": startup_seconds,
                "requests_served": requests_served,
                "cheapest": cheapest,
                "token": os.urandom(8).hex(),
            }
        ).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


print(f"catalogue ready in {startup_seconds}s", flush=True)
HTTPServer(("0.0.0.0", 8080), Handler).serve_forever()
