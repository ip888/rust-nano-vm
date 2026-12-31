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
        try:
            with nv.forked_vm(snap.id) as fork:
                print(f"forked in {fork.fork_ms} ms")
        finally:
            nv.delete_snapshot(snap.id)
    finally:
        nv.destroy_vm(vm.id)
```

### One fork per pytest test

Use a running control plane and an existing warm snapshot with a guest agent.
Set `NANOVM_URL`, `NANOVM_TOKEN` and `NANOVM_SNAPSHOT_ID` in the test environment.
This example assumes the Python demo guest includes BusyBox.

```python
import os

import pytest
from nanovm import NanoVM


@pytest.fixture
def guest():
    with NanoVM(os.environ["NANOVM_URL"], api_token=os.environ["NANOVM_TOKEN"]) as nv:
        with nv.forked_vm(int(os.environ["NANOVM_SNAPSHOT_ID"])) as fork:
            yield nv, fork.vm


def test_guest(guest):
    nv, vm = guest
    assert nv.exec_vm(vm.id, "/nanovm/busybox", args=["true"]).exit_code == 0
```

With `AsyncNanoVM`, use `async with nv.forked_vm(snapshot_id) as fork`.
The context manager attempts one child deletion on exit, even after an assertion
fails. It leaves the source snapshot available for the next test. Cleanup errors
propagate. Check the VM inventory if the process dies, the fork response is lost
or teardown is interrupted. Check application readiness before using a service.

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

### Independent services from a Compose file

For tests that need several independent guests, use an image-only Compose
project and an explicit mapping from exact image references to trusted warm
snapshot IDs on the current server. Pin each image as `repository@sha256:…`.
Keep the mapping with your test setup. The client trusts this mapping and
cannot verify how the snapshots were produced.

Export a trusted local file with the Compose CLI, or pass an equivalent
Python dictionary. This command leaves interpolation and normalization off.

```sh
docker compose -f compose.yaml config --no-normalize --no-interpolate --format json > services.json
```

For two services named `catalogue-a` and `catalogue-b` using the same pinned
image, set `CATALOGUE_IMAGE` to the exact reference and `NANOVM_SNAPSHOT_ID`
to the corresponding snapshot ID.

```python
import json
import os
from pathlib import Path

from nanovm import NanoVM
from nanovm.compose import fork_services

project = json.loads(Path("services.json").read_text())
bindings = {os.environ["CATALOGUE_IMAGE"]: int(os.environ["NANOVM_SNAPSHOT_ID"])}
with NanoVM(os.environ["NANOVM_URL"], api_token=os.environ["NANOVM_TOKEN"]) as nv:
    with fork_services(nv, project, bindings) as copies:
        assert copies["catalogue-a"].vm.id != copies["catalogue-b"].vm.id
```

Only the top-level `services` mapping and each service's `image` field are
accepted. Every entry gets its own VM. This helper does not run Docker,
pull images, recreate Compose networks or connect services. Check readiness
yourself. Ensure enough capacity for all children at the same time.
Unsupported fields, such as volumes, secrets, environment overrides, ports
or dependencies, fail validation before any fork.

If acquisition or the test fails, teardown attempts each known child in
reverse order. Source snapshots remain available. Check the server inventory
after interrupted requests or cleanup errors. With `AsyncNanoVM`, use
`async with async_fork_services(nv, project, bindings)` from the same module.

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
