# NanoVM Python SDK

Python client for the [NanoVM](https://nanovm.app) control-plane REST API.
NanoVM is a sub-second microVM sandbox for AI-agent code execution: cold start
and fork-from-snapshot run in milliseconds on KVM, with per-tenant isolation.

The SDK follows the published `docs/openapi.json` spec: VM lifecycle, exec
(blocking and streamed), file read/write, snapshot + fork, the high-level
`sandbox/invoke` action, API-key management, usage and health.

## Install

> ⚠️ **No PyPI release yet.** The `nanovm` name on PyPI already belongs
> to an unrelated company at [nanovm.dev](https://nanovm.dev) — running
> `pip install nanovm` would fetch *their* code, not this one. Pick a
> package name (see `clients/RELEASING.md`) and set up Trusted Publishing
> before the first release. Until then, install from source:
>
> ```bash
> pip install "git+https://github.com/ip888/Rust-nano-vm.git#subdirectory=clients/python"
> # or, for local development:
> git clone https://github.com/ip888/Rust-nano-vm.git
> pip install -e Rust-nano-vm/clients/python
> ```

Requires Python 3.9+. The only runtime dependency is
[`httpx`](https://www.python-httpx.org/).

## Quick start

```python
from nanovm import NanoVM, ExecuteShell

with NanoVM(base_url="https://api.nanovm.app", api_token="nv_...") as nv:
    result = nv.sandbox_invoke(ExecuteShell(command="python -c 'print(2+2)'"))
    print(result.stdout)          # "4\n"
    print(result.duration_ms, "ms, cold_start:", result.cold_start)
```

### VM lifecycle

```python
from nanovm import NanoVM, CreateVmRequest, PortForward

with NanoVM(base_url="https://api.nanovm.app", api_token=TOKEN) as nv:
    vm = nv.create_vm(CreateVmRequest(
        vcpus=2,
        memory_mib=2048,
        net_backend="smoltcp",
        port_forwards=[PortForward(guest_port=8080)],
    ))
    nv.start_vm(vm.id)
    try:
        snap = nv.snapshot_vm(vm.id)
        fork = nv.fork_snapshot(snap.id)
        print(f"forked in {fork.fork_ms} ms")
    finally:
        nv.destroy_vm(vm.id)
```

### Streaming exec

```python
from nanovm import NanoVM, StdoutFrame, StderrFrame, ExitFrame

with NanoVM(base_url=URL, api_token=TOKEN) as nv:
    for frame in nv.exec_stream(vm_id=42, program="bash", args=["-c", "for i in 1 2 3; do echo $i; sleep 1; done"]):
        if isinstance(frame, StdoutFrame):
            print(frame.data.decode(), end="")
        elif isinstance(frame, StderrFrame):
            print("STDERR:", frame.data.decode(), end="")
        elif isinstance(frame, ExitFrame):
            print("exit", frame.exit_code, "in", frame.duration_ms, "ms")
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

The Python SDK defaults to a 30-second read timeout. For hooked forks,
configure the client with `NanoVM(base_url=URL, api_token=TOKEN, timeout=120.0)`
or use the same `timeout` option on `AsyncNanoVM`. This example allows
120 seconds per network operation. Choose a timeout that covers
the server's full 60-second acknowledgment window plus restore and
network overhead. A timed-out fork can still succeed. A child absent
from the current VM inventory may appear later. Retry only after
confirming that the original request failed. If the outcome remains
unknown, avoid an automatic retry that could create a second VM.

```python
from nanovm import NanoVM, CreateVmRequest

with NanoVM(base_url=URL, api_token=TOKEN) as nv:
    for t in nv.list_templates():
        print(t.name, t.description, t.visibility, t.rootfs_kind)
    sample = nv.get_template("alpine-base")
    vm = nv.create_vm(CreateVmRequest(template=sample.name, memory_mib=128))
    try:
        nv.start_vm(vm.id)
    finally:
        nv.destroy_vm(vm.id)
```

This example requests a start and then destroys the VM. It does not wait
for an application to become ready. Looking up an unknown or inaccessible
name raises `NotFoundError` (404). Creation requires a developer or
administrator. A viewer receives `AuthError` (403). Authorization, VM
capacity and budget checks can reject creation before template lookup.

### Async

```python
import asyncio
from nanovm import AsyncNanoVM, ExecutePython

async def main():
    async with AsyncNanoVM(base_url=URL, api_token=TOKEN) as nv:
        r = await nv.sandbox_invoke(ExecutePython(code="print('hi')"))
        print(r.stdout)

asyncio.run(main())
```

## Error handling

Every non-2xx response raises a typed exception you can catch:

| Status | Exception             |
| -----: | --------------------- |
|    401 | `AuthError`           |
|    402 | `PaymentRequired`     |
|    403 | `AuthError`           |
|    404 | `NotFoundError`       |
|    409 | `ConflictError`       |
|    429 | `RateLimited` (with `retry_after_secs`) |
|    501 | `NotImplementedByServer` |
|  other | `ApiError`            |

All of these inherit from `NanoVMError`.

## Development

```bash
pip install -e '.[dev]'
pytest -q
ruff check src tests
mypy src tests/template_types.py
```

## License

Apache-2.0 OR MIT, at your option.
