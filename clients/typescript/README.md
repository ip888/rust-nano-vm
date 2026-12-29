# @nanovm/sdk

TypeScript SDK for the [NanoVM](https://nanovm.app) control-plane REST API.
NanoVM is a sub-second microVM sandbox for AI-agent code execution: cold
start and fork-from-snapshot run in milliseconds on KVM, with per-tenant
isolation.

The SDK follows the published `docs/openapi.json` spec and covers every
documented v1 route: VM lifecycle, exec (blocking and streamed), file
read/write, snapshot + fork, the high-level `sandbox/invoke` action,
API-key management, usage and health.

## Install

> ⚠️ **No npm release yet.** The `@nanovm` npm scope already belongs
> to an unrelated company at [nanovm.dev](https://nanovm.dev) — running
> `npm install @nanovm/sdk` would fetch *their* code, not this one.
> Pick a package name (see `clients/RELEASING.md`) and set up Trusted
> Publishing before the first release. Until then, install from source:
>
> ```bash
> git clone https://github.com/ip888/Rust-nano-vm.git
> cd Rust-nano-vm/clients/typescript
> npm install
> npm run build
> # link into a consumer project:
> npm link
> cd /path/to/your/project && npm link @nanovm/sdk
> ```

Works on Node 18+ and modern browsers. There is no runtime dependency — the
SDK uses the platform `fetch`.

## Quick start

```ts
import { NanoVM } from "@nanovm/sdk";

const nv = new NanoVM({ baseUrl: "https://api.nanovm.app", apiToken: "nv_..." });

const result = await nv.sandboxInvoke({
  action: "execute_shell",
  command: "python -c 'print(2+2)'",
});
console.log(result.stdout);          // "4\n"
console.log(result.duration_ms, "ms, cold_start:", result.cold_start);
```

### VM lifecycle

```ts
const vm = await nv.createVm({
  vcpus: 2,
  memory_mib: 2048,
  net_backend: "smoltcp",
  port_forwards: [{ guest_port: 8080 }],
});
try {
  await nv.startVm(vm.id);
  const snap = await nv.snapshotVm(vm.id);
  try {
    await nv.withForkedVm(snap.id, (fork) => {
      console.log(`forked in ${fork.fork_ms} ms`);
    });
  } finally {
    await nv.deleteSnapshot(snap.id);
  }
} finally {
  await nv.destroyVm(vm.id);
}
```

### One fork per Node.js test

Set `NANOVM_URL`, `NANOVM_TOKEN` and `NANOVM_SNAPSHOT_ID` for a control plane
with a warm demo snapshot. This ESM example needs the demo guest's BusyBox.
Use a separate application readiness check before making service requests.

```js
import assert from "node:assert/strict";
import test from "node:test";
import { NanoVM } from "@nanovm/sdk";

const nv = new NanoVM({
  baseUrl: process.env.NANOVM_URL,
  apiToken: process.env.NANOVM_TOKEN,
});

test("guest can execute commands", async () => {
  await nv.withForkedVm(Number(process.env.NANOVM_SNAPSHOT_ID), async ({ vm }) => {
    const result = await nv.execVm(vm.id, { program: "/nanovm/busybox", args: ["true"] });
    assert.equal(result.exit_code, 0);
  });
});
```

Await the callback's work before returning. The helper deletes the child once
the callback settles and leaves the source snapshot available. An optional third
argument cancels acquisition only. If both the callback and deletion fail,
`AggregateError.errors` contains the two failures in that order. Inspect the VM
inventory after process termination, a lost fork response or failed teardown.

### Streaming exec

```ts
for await (const frame of nv.execStream(42, { program: "bash", args: ["-c", "for i in 1 2 3; do echo $i; sleep 1; done"] })) {
  if (frame.kind === "stdout") process.stdout.write(frame.data);
  else if (frame.kind === "stderr") process.stderr.write(frame.data);
  else console.log("exit", frame.exit_code, "in", frame.duration_ms, "ms");
}
```

### Named templates

**Mock backend lifecycle example.** The sample registry (`deploy/templates/templates.sample.json`)
defines one public block template, `alpine-base`. The example assumes the
operator has installed its kernel and root filesystem and configured
`NANOVM_TEMPLATES_PATH`. A server without a registry returns an empty list.
The sample's Firecracker ELF `vmlinux` is incompatible with the KVM
backend's bzImage loader.

For real KVM, follow the repository's `tools/demo/README.md` to configure
a trusted version 2 initramfs template with a matching bzImage. Use that
template's name, memory, forwarded ports and readiness procedure. The
Python catalogue, for example, needs 384 MiB, port 8080 and an initial
clock update before it serves requests.

The registry returns `public` for shared templates and `org` for templates
visible only to their owning organization. Older servers can omit `rootfs_kind`.
For `initramfs` and `initramfs+fork-hook`, leave `kernel`, `rootfs`, `cmdline`
and `snapshot_dir` unset. Both archive modes require a version 2 registry
and verified kernel and archive hashes. The sample uses version 1.
For `initramfs+fork-hook` the guest must acknowledge each fork with its
matching fork ID within 60 seconds. The fork fails if the acknowledgment
is missing or stale, even when the parent started successfully.

The SDK waits 30 seconds by default for response headers. For hooked
forks, set `timeoutMs` on the client, for example
`new NanoVM({ baseUrl, apiToken, timeoutMs: 120_000 })`. This allows
120 seconds for the fetch to return headers. Choose a timeout that covers
the server's full 60-second acknowledgment window plus restore and
network overhead. A timed-out fork can still succeed. A child absent
from the current VM inventory may appear later. Retry only after
confirming that the original request failed. If the outcome remains
unknown, avoid an automatic retry that could create a second VM.

```ts
const templates = await nv.listTemplates();
for (const t of templates) console.log(t.name, t.description, t.visibility, t.rootfs_kind);

const sample = await nv.getTemplate("alpine-base");
const vm = await nv.createVm({ template: sample.name, memory_mib: 128 });
try {
  await nv.startVm(vm.id);
} finally {
  await nv.destroyVm(vm.id);
}
```

This example requests a start and then destroys the VM. It does not wait
for an application to become ready. Looking up an unknown or inaccessible
name raises `NotFoundError` (404). Creation requires a developer or
administrator. A viewer receives `AuthError` (403). Authorization, VM
capacity and budget checks can reject creation before template lookup.

### Cancellation

Every method takes an optional `AbortSignal` as its last argument. Pair it
with `AbortController` to cancel a slow call:

```ts
const ctl = new AbortController();
setTimeout(() => ctl.abort(), 5_000);
await nv.sandboxInvoke({ action: "execute_shell", command: "sleep 60" }, ctl.signal);
```

## Error handling

Every non-2xx response rejects with a typed error:

| Status | Class                   |
| -----: | ----------------------- |
|    401 | `AuthError`             |
|    402 | `PaymentRequired`       |
|    403 | `AuthError`             |
|    404 | `NotFoundError`         |
|    409 | `ConflictError`         |
|    429 | `RateLimited` (with `retryAfterSecs`) |
|    501 | `NotImplementedByServer`|
|  other | `ApiError`              |

All of these extend `NanoVMError`.

```ts
import { RateLimited } from "@nanovm/sdk";

try {
  await nv.sandboxInvoke({ action: "execute_shell", command: "echo hi" });
} catch (e) {
  if (e instanceof RateLimited) {
    await new Promise((r) => setTimeout(r, (e.retryAfterSecs ?? 1) * 1000));
    // retry …
  } else {
    throw e;
  }
}
```

## Development

Tests use the built-in Node.js test runner through `tsx`. Use `npm run test:watch`
to rerun on changes. The development toolchain pins esbuild 0.28.2 to cover
both tsup and tsx. Revisit the override when tsup accepts a patched release
directly. Check both module formats after changing the build tools.

```bash
npm install
npm run lint
npm run typecheck
npm test
npm run build
```

## License

Apache-2.0 OR MIT, at your option.
