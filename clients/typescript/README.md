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
await nv.startVm(vm.id);
try {
  const snap = await nv.snapshotVm(vm.id);
  const fork = await nv.forkSnapshot(snap.id);
  console.log(`forked in ${fork.fork_ms} ms`);
} finally {
  await nv.destroyVm(vm.id);
}
```

### Streaming exec

```ts
for await (const frame of nv.execStream(42, { program: "bash", args: ["-c", "for i in 1 2 3; do echo $i; sleep 1; done"] })) {
  if (frame.kind === "stdout") process.stdout.write(frame.data);
  else if (frame.kind === "stderr") process.stderr.write(frame.data);
  else console.log("exit", frame.exit_code, "in", frame.duration_ms, "ms");
}
```

### Named templates

```ts
const templates = await nv.listTemplates();
for (const t of templates) console.log(t.name, t.description, t.visibility);

const vm = await nv.createVm({ template: "python-3.12", memory_mib: 2048 });
```

Unknown or out-of-tenancy template names return `NotFoundError` (never
`AuthError`), so callers can't probe other orgs' template inventories.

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

```bash
npm install
npm run lint
npm run typecheck
npm test
npm run build
```

## License

Apache-2.0 OR MIT, at your option.
