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

```python
from nanovm import NanoVM, CreateVmRequest

with NanoVM(base_url=URL, api_token=TOKEN) as nv:
    for t in nv.list_templates():
        print(t.name, t.description, t.visibility)
    vm = nv.create_vm(CreateVmRequest(template="python-3.12", memory_mib=2048))
```

Unknown or out-of-tenancy template names return `NotFoundError` (never
`AuthError`), so callers can't probe other orgs' template inventories.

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
mypy src
```

## License

Apache-2.0 OR MIT, at your option.
