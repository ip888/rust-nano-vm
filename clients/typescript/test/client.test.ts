import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  AuthError,
  ConflictError,
  NanoVM,
  NotFoundError,
  NotImplementedByServer,
  PaymentRequired,
  RateLimited,
  StreamError,
} from "../src/index.js";
import type { StreamFrame } from "../src/index.js";

interface Captured {
  url: string;
  method: string;
  headers: Record<string, string>;
  body: string | undefined;
  signal?: AbortSignal | null;
}

function jsonResponse(status: number, body: unknown, extraHeaders: Record<string, string> = {}): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json", ...extraHeaders },
  });
}

function fakeFetch(handler: (req: Captured) => Response | Promise<Response>): {
  calls: Captured[];
  fn: typeof fetch;
} {
  const calls: Captured[] = [];
  const fn = (async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
    const headers: Record<string, string> = {};
    if (init?.headers) {
      new Headers(init.headers).forEach((v, k) => {
        headers[k.toLowerCase()] = v;
      });
    }
    const captured: Captured = {
      url: typeof input === "string" ? input : input.toString(),
      method: init?.method ?? "GET",
      signal: init?.signal,
      headers,
      body: typeof init?.body === "string" ? init.body : undefined,
    };
    calls.push(captured);
    return handler(captured);
  }) as typeof fetch;
  return { calls, fn };
}

describe("NanoVM client", () => {
  it("sends bearer + user-agent on health", async () => {
    const { calls, fn } = fakeFetch(() =>
      jsonResponse(200, {
        ok: true,
        backend: "mock",
        version: "0.0.4",
        uptime_secs: 1,
        started_at: "2026-12-25T00:00:00Z",
      }),
    );
    const nv = new NanoVM({ baseUrl: "http://example", apiToken: "nv_abc", fetch: fn });
    const h = await nv.health();
    assert.equal(h.backend, "mock");
    const call = calls[0]!;
    assert.equal(call.url, "http://example/v1/health");
    assert.equal(call.headers["authorization"], "Bearer nv_abc");
    assert.match(call.headers["user-agent"], /^nanovm-typescript\//);
  });

  it("createVm sends only set fields", async () => {
    const { calls, fn } = fakeFetch(() =>
      jsonResponse(200, {
        id: 7,
        display: "vm-7",
        state: "created",
        endpoints: [{ guest_port: 80, host_address: "127.0.0.1", host_port: 34567 }],
      }),
    );
    const nv = new NanoVM({ baseUrl: "http://example", apiToken: "t", fetch: fn });
    const vm = await nv.createVm({
      vcpus: 2,
      memory_mib: 1024,
      net_backend: "smoltcp",
      port_forwards: [{ guest_port: 80 }],
    });
    assert.equal(vm.id, 7);
    assert.equal(vm.endpoints[0]?.host_port, 34567);
    assert.deepEqual(JSON.parse(calls[0]!.body!), {
      vcpus: 2,
      memory_mib: 1024,
      net_backend: "smoltcp",
      port_forwards: [{ guest_port: 80 }],
    });
  });

  it("writeFile encodes bytes as JSON array", async () => {
    const { calls, fn } = fakeFetch(() => jsonResponse(200, { bytes: 5 }));
    const nv = new NanoVM({ baseUrl: "http://example", apiToken: "t", fetch: fn });
    const r = await nv.writeFile(1, "/tmp/x", "hello", { mode: 0o600 });
    assert.equal(r.bytes, 5);
    assert.deepEqual(JSON.parse(calls[0]!.body!), {
      path: "/tmp/x",
      content: [104, 101, 108, 108, 111],
      mode: 0o600,
    });
  });

  it("readFile decodes byte array into Uint8Array", async () => {
    const { calls, fn } = fakeFetch(() => jsonResponse(200, { content: [72, 105, 33] }));
    const nv = new NanoVM({ baseUrl: "http://example", apiToken: "t", fetch: fn });
    const r = await nv.readFile(1, "/etc/os-release");
    assert.deepEqual(Array.from(r.content), [72, 105, 33]);
    assert.ok(calls[0]!.url.includes("path=%2Fetc%2Fos-release"));
  });

  it("sandboxInvoke round-trips", async () => {
    const { calls, fn } = fakeFetch(() =>
      jsonResponse(200, { stdout: "4\n", stderr: "", exit_code: 0, duration_ms: 12, cold_start: false }),
    );
    const nv = new NanoVM({ baseUrl: "http://example", apiToken: "t", fetch: fn });
    const r = await nv.sandboxInvoke({
      action: "execute_shell",
      command: "echo 4",
      snapshot: 11,
      timeout_ms: 5000,
    });
    assert.equal(r.stdout, "4\n");
    assert.equal(r.cold_start, false);
    assert.deepEqual(JSON.parse(calls[0]!.body!), {
      action: "execute_shell",
      command: "echo 4",
      snapshot: 11,
      timeout_ms: 5000,
    });
  });

  it("maps error envelopes onto typed exceptions", async () => {
    const cases = [
      { status: 401, cls: AuthError },
      { status: 403, cls: AuthError },
      { status: 404, cls: NotFoundError },
      { status: 409, cls: ConflictError },
      { status: 501, cls: NotImplementedByServer },
    ];
    for (const c of cases) {
      const { fn } = fakeFetch(() => jsonResponse(c.status, { error: { code: "x", message: "m" } }));
      const nv = new NanoVM({ baseUrl: "http://example", apiToken: "t", fetch: fn });
      await assert.rejects(nv.health(), c.cls);
    }
  });

  it("surfaces Retry-After on 429", async () => {
    const { fn } = fakeFetch(() =>
      jsonResponse(
        429,
        { error: { code: "too_many_requests", message: "slow" } },
        { "Retry-After": "42" },
      ),
    );
    const nv = new NanoVM({ baseUrl: "http://example", apiToken: "t", fetch: fn });
    await assert.rejects(nv.health(), (error) => {
      assert.ok(error instanceof RateLimited);
      assert.equal(error.statusCode, 429);
      assert.equal(error.retryAfterSecs, 42);
      return true;
    });
  });

  it("surfaces upgrade_endpoint on 402", async () => {
    const { fn } = fakeFetch(() =>
      jsonResponse(402, {
        error: { code: "payment_required", message: "past due", upgrade_endpoint: "/v1/billing/portal" },
      }),
    );
    const nv = new NanoVM({ baseUrl: "http://example", apiToken: "t", fetch: fn });
    try {
      await nv.health();
      throw new Error("expected throw");
    } catch (e) {
      assert.ok(e instanceof PaymentRequired);
      assert.equal((e as PaymentRequired).upgradeEndpoint, "/v1/billing/portal");
    }
  });

  it("pagination via iterVms", async () => {
    const pages = [
      { vms: [{ id: 1, display: "a", state: "running" }], next: 1 },
      { vms: [{ id: 2, display: "b", state: "stopped" }] },
    ];
    const { fn } = fakeFetch(() => jsonResponse(200, pages.shift() ?? {}));
    const nv = new NanoVM({ baseUrl: "http://example", apiToken: "t", fetch: fn });
    const ids: number[] = [];
    for await (const v of nv.iterVms({ pageSize: 1 })) ids.push(v.id);
    assert.deepEqual(ids, [1, 2]);
  });

  it("execStream decodes SSE frames", async () => {
    const payload =
      "event: stdout\n" +
      "data: " + Buffer.from("hi").toString("base64") + "\n" +
      "\n" +
      "event: stderr\n" +
      "data: " + Buffer.from("err").toString("base64") + "\n" +
      "\n" +
      "event: exit\n" +
      'data: {"exit_code":0,"signal":null,"duration_ms":17}\n' +
      "\n";
    const { fn } = fakeFetch(
      () =>
        new Response(payload, {
          status: 200,
          headers: { "Content-Type": "text/event-stream" },
        }),
    );
    const nv = new NanoVM({ baseUrl: "http://example", apiToken: "t", fetch: fn });
    const frames: StreamFrame[] = [];
    for await (const f of nv.execStream(1, { program: "bash", args: ["-c", "echo hi"] })) {
      frames.push(f);
    }
    assert.equal(frames.length, 3);
    assert.equal(frames[0]!.kind, "stdout");
    assert.equal(new TextDecoder().decode((frames[0] as { data: Uint8Array }).data), "hi");
    assert.equal(frames[1]!.kind, "stderr");
    assert.deepEqual(frames[2], { kind: "exit", exit_code: 0, duration_ms: 17, signal: null });
  });

  it("execStream raises typed error on 404", async () => {
    const { fn } = fakeFetch(() =>
      jsonResponse(404, { error: { code: "not_found", message: "no vm" } }),
    );
    const nv = new NanoVM({ baseUrl: "http://example", apiToken: "t", fetch: fn });
    const iter = nv.execStream(1, { program: "bash" });
    await assert.rejects(iter.next(), NotFoundError);
  });

  it("execStream raises StreamError on event: error", async () => {
    const payload =
      "event: error\n" +
      "data: backend ended exec stream without an exit frame\n" +
      "\n";
    const { fn } = fakeFetch(
      () =>
        new Response(payload, {
          status: 200,
          headers: { "Content-Type": "text/event-stream" },
        }),
    );
    const nv = new NanoVM({ baseUrl: "http://example", apiToken: "t", fetch: fn });
    const iter = nv.execStream(1, { program: "bash" });
    await assert.rejects(iter.next(), StreamError);
  });

  it("listTemplates + getTemplate round-trip", async () => {
    const tmpl = {
      name: "python-3.12",
      description: "Default Python sandbox",
      visibility: "public" as const,
      kernel: "/kernels/bzImage",
      rootfs: "/rootfs/python-3.12.img",
      cmdline: "console=ttyS0 reboot=k panic=1",
      default_vcpus: 2,
      default_memory_mib: 1024,
      labels: { lang: "python" },
    };
    const responses = [
      jsonResponse(200, { templates: [tmpl] }),
      jsonResponse(200, tmpl),
    ];
    const { calls, fn } = fakeFetch(() => responses.shift()!);
    const nv = new NanoVM({ baseUrl: "http://example", apiToken: "t", fetch: fn });
    const list = await nv.listTemplates();
    assert.equal(list.length, 1);
    assert.equal(list[0]!.name, "python-3.12");
    const t = await nv.getTemplate("python-3.12");
    assert.equal(t.default_vcpus, 2);
    assert.equal(t.rootfs_kind, undefined);
    assert.equal(calls[0]!.url, "http://example/v1/templates");
    assert.equal(calls[1]!.url, "http://example/v1/templates/python-3.12");
  });

  it("retains org visibility and boot mode in list and get", async () => {
    for (const kind of ["block", "initramfs", "initramfs+fork-hook"]) {
      const template = {
        name: "team", description: "", visibility: "org", rootfs_kind: kind,
        kernel: "/kernel", rootfs: "/rootfs", cmdline: "",
      };
      const { fn } = fakeFetch(({ url }) => jsonResponse(200,
        url.endsWith("/templates") ? { templates: [template] } : template,
      ));
      const nv = new NanoVM({ baseUrl: "http://example", fetch: fn });
      const item = await nv.getTemplate("team");
      assert.equal(item.visibility, "org");
      assert.equal(item.rootfs_kind, kind);
      assert.deepEqual(await nv.listTemplates(), [item]);
    }
  });

  it("createVm forwards template", async () => {
    const { calls, fn } = fakeFetch(() =>
      jsonResponse(200, { id: 1, display: "vm-1", state: "created", endpoints: [] }),
    );
    const nv = new NanoVM({ baseUrl: "http://example", apiToken: "t", fetch: fn });
    await nv.createVm({ template: "python-3.12", vcpus: 4 });
    assert.deepEqual(JSON.parse(calls[0]!.body!), { template: "python-3.12", vcpus: 4 });
  });

  it("startVm / stopVm handle 204 No Content", async () => {
    const { calls, fn } = fakeFetch(() => new Response(null, { status: 204 }));
    const nv = new NanoVM({ baseUrl: "http://example", apiToken: "t", fetch: fn });
    assert.equal(await nv.startVm(1), undefined);
    assert.equal(await nv.stopVm(1), undefined);
    assert.equal(await nv.destroyVm(1), undefined);
    assert.equal(calls.length, 3);
  });

  it("healthz does not send Authorization", async () => {
    const { calls, fn } = fakeFetch(() => new Response(null, { status: 200 }));
    const nv = new NanoVM({ baseUrl: "http://example", apiToken: "nv_secret", fetch: fn });
    await nv.healthz();
    assert.equal(calls[0]!.url, "http://example/healthz");
    assert.equal(calls[0]!.headers["authorization"], undefined);
    // Sanity check: the bearer is still sent on authenticated calls.
    calls.length = 0;
    await nv.usage().catch(() => undefined);
    assert.equal(calls[0]!.headers["authorization"], "Bearer nv_secret");
  });

  it("joins query params via listVms", async () => {
    const { calls, fn } = fakeFetch(() => jsonResponse(200, { vms: [] }));
    const nv = new NanoVM({ baseUrl: "http://example/", apiToken: "t", fetch: fn });
    await nv.listVms({ limit: 50, after: 10 });
    assert.equal(calls[0]!.url, "http://example/v1/vms?limit=50&after=10");
  });
});

describe("withForkedVm", () => {
  function setup(create = 200, cleanup = 204) {
    const { calls, fn } = fakeFetch(({ method }) =>
      method === "POST"
        ? jsonResponse(create, { vm: { id: 9 }, fork_ms: 13 })
        : new Response(null, { status: cleanup }),
    );
    return { nv: new NanoVM({ baseUrl: "http://test", fetch: fn }), calls };
  }

  it("returns the callback result after deleting only the original child", async () => {
    const { nv, calls } = setup();
    const result = await nv.withForkedVm(5, async (fork) => {
      assert.equal(calls.length, 1);
      fork.vm.id = 42;
      return fork.fork_ms;
    });
    assert.equal(result, 13);
    assert.deepEqual(calls.map(({ method, url }) => [method, url]), [
      ["POST", "http://test/v1/snapshots/5/fork"],
      ["DELETE", "http://test/v1/vms/9"],
    ]);
  });

  it("deletes even if the caller aborts and the callback rejects", async () => {
    const { nv, calls } = setup();
    const controller = new AbortController();
    const error = new Error("assertion failed");
    const result = nv.withForkedVm(5, async () => {
      controller.abort();
      throw error;
    }, controller.signal);
    await assert.rejects(result, (cause) => cause === error);
    assert.equal(calls[1]?.method, "DELETE");
    assert.ok(!calls[1]?.signal?.aborted);
  });

  it("does not attempt deletion when acquisition fails", async () => {
    const { nv, calls } = setup(404);
    await assert.rejects(nv.withForkedVm(5, () => 1), NotFoundError);
    assert.equal(calls.length, 1);
  });

  it("rejects on failed cleanup without retrying", async () => {
    const { nv, calls } = setup(200, 409);
    await assert.rejects(nv.withForkedVm(5, () => 1), ConflictError);
    assert.equal(calls.length, 2);
  });

  it("preserves both the synchronous test error and the cleanup error", async () => {
    const { nv, calls } = setup(200, 409);
    const failure = new Error("assertion failed");
    const result = nv.withForkedVm(5, () => { throw failure; });
    await assert.rejects(result, (error) => {
      assert.ok(error instanceof AggregateError);
      assert.equal(error.errors.length, 2);
      assert.equal(error.errors[0], failure);
      assert.ok(error.errors[1] instanceof ConflictError);
      return true;
    });
    assert.equal(calls.length, 2);
  });
});
