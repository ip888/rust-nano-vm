/**
 * Minimal Server-Sent Events parser for the control plane's
 * `POST /v1/vms/:id/exec/stream` endpoint.
 *
 * The control plane only emits single-line `data:` fields (base64 bytes or
 * a one-shot JSON object), so this parser does not need to concatenate
 * multi-line data frames — but it does tolerate lone-CR and CR+LF line
 * terminators, UTF-8 chunk boundaries that fall mid-character, and
 * SSE heartbeat comment lines (`:keep-alive`).
 */

import { StreamError } from "./errors.js";
import type { ExitFrame, StderrFrame, StdoutFrame, StreamFrame } from "./models.js";

const DECODER = new TextDecoder("utf-8");

interface ParsedBlock {
  event: string;
  data: string;
}

function* parseBlocks(buffer: string): Generator<ParsedBlock> {
  // Yields blocks separated by blank lines. The caller passes a buffer with
  // the trailing (possibly incomplete) block still attached — walk until
  // the last double-newline and let the caller keep the remainder.
  let event = "";
  let data = "";
  for (const raw of buffer.split(/\r\n|\r|\n/)) {
    const line = raw;
    if (line === "") {
      if (event !== "" || data !== "") {
        yield { event, data };
      }
      event = "";
      data = "";
      continue;
    }
    if (line.startsWith(":")) continue;
    const colon = line.indexOf(":");
    let field: string;
    let value: string;
    if (colon === -1) {
      field = line;
      value = "";
    } else {
      field = line.slice(0, colon);
      value = line.slice(colon + 1);
      if (value.startsWith(" ")) value = value.slice(1);
    }
    if (field === "event") event = value;
    else if (field === "data") data = value;
  }
}

function decodeFrame(event: string, data: string): StreamFrame | null {
  if (event === "stdout") {
    return { kind: "stdout", data: base64ToBytes(data) } satisfies StdoutFrame;
  }
  if (event === "stderr") {
    return { kind: "stderr", data: base64ToBytes(data) } satisfies StderrFrame;
  }
  if (event === "exit") {
    const payload = data
      ? (JSON.parse(data) as { exit_code?: number | null; signal?: number | null; duration_ms?: number })
      : {};
    return {
      kind: "exit",
      exit_code: payload.exit_code ?? null,
      signal: payload.signal ?? null,
      duration_ms: payload.duration_ms ?? 0,
    } satisfies ExitFrame;
  }
  if (event === "error") {
    throw new StreamError(data || "unknown exec stream error");
  }
  return null;
}

function base64ToBytes(b64: string): Uint8Array {
  if (b64.length === 0) return new Uint8Array();
  // Node 18+ and modern browsers both expose `atob`. Prefer `Buffer` on Node
  // for speed when available (no-op elsewhere).
  const g = globalThis as { Buffer?: { from(data: string, enc: string): Uint8Array } };
  if (g.Buffer) {
    const buf = g.Buffer.from(b64, "base64");
    // Copy into a plain Uint8Array so the shape is identical on all runtimes.
    return new Uint8Array(buf);
  }
  const binary = atob(b64);
  const out = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) out[i] = binary.charCodeAt(i);
  return out;
}

/**
 * Consume a `ReadableStream<Uint8Array>` SSE body and yield decoded frames.
 *
 * Returns when the stream closes cleanly; the caller should break when an
 * {@link ExitFrame} arrives if it wants early termination.
 */
export async function* parseSseStream(
  stream: ReadableStream<Uint8Array>,
): AsyncGenerator<StreamFrame, void, void> {
  const reader = stream.getReader();
  let buffer = "";
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      buffer += DECODER.decode(value, { stream: true });
      // Flush every completed block (anything up to the last double-newline).
      const lastBreak = Math.max(buffer.lastIndexOf("\n\n"), buffer.lastIndexOf("\r\n\r\n"));
      if (lastBreak === -1) continue;
      const flushable = buffer.slice(0, lastBreak + 1);
      buffer = buffer.slice(lastBreak + 1);
      for (const block of parseBlocks(flushable)) {
        const frame = decodeFrame(block.event, block.data);
        if (frame) yield frame;
      }
    }
    // Drain any residual block that didn't come with a terminating blank line.
    const tail = DECODER.decode();
    if (tail) buffer += tail;
    if (buffer.length > 0) {
      for (const block of parseBlocks(buffer + "\n\n")) {
        const frame = decodeFrame(block.event, block.data);
        if (frame) yield frame;
      }
    }
  } finally {
    reader.releaseLock();
  }
}
