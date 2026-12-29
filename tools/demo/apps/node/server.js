// Small HTTP service with an expensive start: it builds an in-memory search
// index before it can answer. No npm dependencies.
const http = require("node:http");
const fs = require("node:fs");

const ROWS = Number(process.env.ROWS || 300000);
const started = process.hrtime.bigint();
const index = new Map();
for (let i = 0; i < ROWS; i++) {
  const price = (i * 7919) % 100000;
  if (!index.has(price)) index.set(price, []);
  index.get(price).push(`product-${i}`);
}
const startupSeconds = Number(process.hrtime.bigint() - started) / 1e9;
let requestsServed = 0;

// Read the kernel generator directly. OpenSSL keeps its own generator state in
// process memory, and that memory is copied into every fork.
function kernelRandomHex(bytes) {
  const buffer = Buffer.alloc(bytes);
  const fd = fs.openSync("/dev/urandom", "r");
  try {
    let offset = 0;
    while (offset < bytes) {
      const count = fs.readSync(fd, buffer, offset, bytes - offset, null);
      if (count === 0) throw new Error("unexpected end of /dev/urandom");
      offset += count;
    }
    return buffer.toString("hex");
  } finally {
    fs.closeSync(fd);
  }
}

http
  .createServer((req, res) => {
    requestsServed += 1;
    const body = JSON.stringify({
      app: "node",
      rows_in_memory: ROWS,
      startup_seconds: Number(startupSeconds.toFixed(2)),
      requests_served: requestsServed,
      cheapest: index.get(0)[0],
      token: kernelRandomHex(8),
    });
    res.writeHead(200, {
      "Content-Type": "application/json",
      "Content-Length": Buffer.byteLength(body),
    });
    res.end(body);
  })
  .listen(8080, "0.0.0.0", () => console.log("index ready"));
