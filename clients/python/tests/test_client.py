"""HTTP-level tests for the NanoVM SDK, driven by an in-process httpx transport.

The control-plane REST contract is covered by the Rust side; these tests only
assert the SDK's shape: URLs, headers, request bodies, response decoding,
error mapping, and SSE frame parsing.
"""

from __future__ import annotations

import base64
import json
from typing import Any, Callable, List, Tuple

import httpx
import pytest

from nanovm import (
    ApiError,
    AsyncNanoVM,
    AuthError,
    ConflictError,
    CreateVmRequest,
    ExecuteShell,
    ExitFrame,
    NanoVM,
    NotFoundError,
    PortForward,
    RateLimited,
    StderrFrame,
    StdoutFrame,
)
from nanovm.errors import NotImplementedByServer, PaymentRequired, StreamError

Handler = Callable[[httpx.Request], httpx.Response]


def _mock(handler: Handler) -> httpx.MockTransport:
    return httpx.MockTransport(handler)


def test_bearer_header_and_user_agent() -> None:
    seen: List[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        seen.append(request)
        return httpx.Response(
            200,
            json={
                "ok": True,
                "backend": "mock",
                "version": "0.0.4",
                "uptime_secs": 1,
                "started_at": "2026-12-25T00:00:00Z",
            },
        )

    with NanoVM("http://example", api_token="nv_abc", transport=_mock(handler)) as nv:
        h = nv.health()
    assert h.backend == "mock"
    assert seen[0].headers["Authorization"] == "Bearer nv_abc"
    assert seen[0].headers["User-Agent"].startswith("nanovm-python/")
    assert str(seen[0].url).endswith("/v1/health")


def test_create_vm_sends_only_set_fields() -> None:
    bodies: List[dict[str, Any]] = []

    def handler(request: httpx.Request) -> httpx.Response:
        bodies.append(json.loads(request.content))
        return httpx.Response(
            200,
            json={
                "id": 7,
                "display": "vm-7",
                "state": "created",
                "endpoints": [{"guest_port": 80, "host_address": "127.0.0.1", "host_port": 34567}],
            },
        )

    with NanoVM("http://example", api_token="t", transport=_mock(handler)) as nv:
        vm = nv.create_vm(
            CreateVmRequest(
                vcpus=2,
                memory_mib=1024,
                net_backend="smoltcp",
                port_forwards=[PortForward(guest_port=80)],
            )
        )
    assert vm.id == 7
    assert vm.endpoints[0].host_port == 34567
    body = bodies[0]
    assert body == {
        "vcpus": 2,
        "memory_mib": 1024,
        "net_backend": "smoltcp",
        "port_forwards": [{"guest_port": 80, "host_address": "127.0.0.1", "host_port": 0}],
    }


def test_write_file_encodes_bytes_as_array() -> None:
    bodies: List[dict[str, Any]] = []

    def handler(request: httpx.Request) -> httpx.Response:
        bodies.append(json.loads(request.content))
        return httpx.Response(200, json={"bytes": 5})

    with NanoVM("http://example", api_token="t", transport=_mock(handler)) as nv:
        resp = nv.write_file(1, "/tmp/x", b"hello", mode=0o600)
    assert resp.bytes_written == 5
    assert bodies[0] == {"path": "/tmp/x", "content": [104, 101, 108, 108, 111], "mode": 0o600}


def test_read_file_decodes_byte_array() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.params["path"] == "/etc/os-release"
        return httpx.Response(200, json={"content": [72, 105, 33]})

    with NanoVM("http://example", api_token="t", transport=_mock(handler)) as nv:
        r = nv.read_file(1, "/etc/os-release")
    assert r.content == b"Hi!"


def test_exec_vm_body_and_env_pairs() -> None:
    bodies: List[dict[str, Any]] = []

    def handler(request: httpx.Request) -> httpx.Response:
        bodies.append(json.loads(request.content))
        return httpx.Response(
            200, json={"stdout": "ok\n", "stderr": "", "duration_ms": 3, "exit_code": 0}
        )

    with NanoVM("http://example", api_token="t", transport=_mock(handler)) as nv:
        r = nv.exec_vm(1, "/bin/sh", args=["-c", "echo ok"], env=[("A", "1")], timeout_ms=1000)
    assert r.exit_code == 0 and r.stdout == "ok\n"
    assert bodies[0] == {
        "program": "/bin/sh",
        "args": ["-c", "echo ok"],
        "env": [["A", "1"]],
        "timeout_ms": 1000,
    }


def test_sandbox_invoke_shape() -> None:
    bodies: List[dict[str, Any]] = []

    def handler(request: httpx.Request) -> httpx.Response:
        bodies.append(json.loads(request.content))
        return httpx.Response(
            200,
            json={
                "stdout": "4\n",
                "stderr": "",
                "exit_code": 0,
                "duration_ms": 12,
                "cold_start": False,
            },
        )

    with NanoVM("http://example", api_token="t", transport=_mock(handler)) as nv:
        r = nv.sandbox_invoke(ExecuteShell(command="echo 4", snapshot=11, timeout_ms=5000))
    assert r.stdout == "4\n" and r.cold_start is False
    assert bodies[0] == {
        "action": "execute_shell",
        "command": "echo 4",
        "snapshot": 11,
        "timeout_ms": 5000,
    }


def test_error_envelope_maps_to_typed_exceptions() -> None:
    cases: List[Tuple[int, dict[str, Any], type[ApiError]]] = [
        (401, {"error": {"code": "unauthorized", "message": "nope"}}, AuthError),
        (403, {"error": {"code": "forbidden", "message": "no"}}, AuthError),
        (404, {"error": {"code": "not_found", "message": "gone"}}, NotFoundError),
        (409, {"error": {"code": "conflict", "message": "state"}}, ConflictError),
        (501, {"error": {"code": "unsupported", "message": "no store"}}, NotImplementedByServer),
    ]
    for status, body, cls in cases:
        def handler(request: httpx.Request, status=status, body=body) -> httpx.Response:
            return httpx.Response(status, json=body)

        with NanoVM("http://example", api_token="t", transport=_mock(handler)) as nv:
            with pytest.raises(cls) as excinfo:
                nv.health()
        assert excinfo.value.status_code == status
        assert excinfo.value.code == body["error"]["code"]


def test_rate_limited_reads_retry_after() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            429,
            json={"error": {"code": "too_many_requests", "message": "slow down"}},
            headers={"Retry-After": "42"},
        )

    with NanoVM("http://example", api_token="t", transport=_mock(handler)) as nv:
        with pytest.raises(RateLimited) as excinfo:
            nv.health()
    assert excinfo.value.retry_after_secs == 42


def test_payment_required_surfaces_upgrade_endpoint() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            402,
            json={
                "error": {
                    "code": "payment_required",
                    "message": "subscription past due",
                    "upgrade_endpoint": "/v1/billing/portal",
                }
            },
        )

    with NanoVM("http://example", api_token="t", transport=_mock(handler)) as nv:
        with pytest.raises(PaymentRequired) as excinfo:
            nv.health()
    assert excinfo.value.upgrade_endpoint == "/v1/billing/portal"


def test_pagination_iter_vms() -> None:
    pages = [
        {"vms": [{"id": 1, "display": "a", "state": "running"}], "next": 1},
        {"vms": [{"id": 2, "display": "b", "state": "stopped"}]},
    ]

    def handler(request: httpx.Request) -> httpx.Response:
        page = pages.pop(0)
        return httpx.Response(200, json=page)

    with NanoVM("http://example", api_token="t", transport=_mock(handler)) as nv:
        ids = [vm.id for vm in nv.iter_vms(page_size=1)]
    assert ids == [1, 2]


def test_exec_stream_decodes_frames() -> None:
    chunks = (
        f"event: stdout\n"
        f"data: {base64.b64encode(b'hi').decode()}\n"
        f"\n"
        f"event: stderr\n"
        f"data: {base64.b64encode(b'err').decode()}\n"
        f"\n"
        f"event: exit\n"
        f'data: {{"exit_code":0,"signal":null,"duration_ms":17}}\n'
        f"\n"
    )

    def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            200,
            content=chunks.encode(),
            headers={"content-type": "text/event-stream"},
        )

    frames: List[Any] = []
    with NanoVM("http://example", api_token="t", transport=_mock(handler)) as nv:
        for frame in nv.exec_stream(1, "bash", args=["-c", "echo hi"]):
            frames.append(frame)
    assert len(frames) == 3
    assert isinstance(frames[0], StdoutFrame) and frames[0].data == b"hi"
    assert isinstance(frames[1], StderrFrame) and frames[1].data == b"err"
    assert isinstance(frames[2], ExitFrame) and frames[2].exit_code == 0


def test_exec_stream_error_envelope_is_raised() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            404, json={"error": {"code": "not_found", "message": "no vm"}}
        )

    with NanoVM("http://example", api_token="t", transport=_mock(handler)) as nv:
        with pytest.raises(NotFoundError):
            list(nv.exec_stream(1, "bash"))


def test_exec_stream_error_event_raises_stream_error() -> None:
    body = (
        "event: error\n"
        "data: backend ended exec stream without an exit frame\n"
        "\n"
    )

    def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            200,
            content=body.encode(),
            headers={"content-type": "text/event-stream"},
        )

    with NanoVM("http://example", api_token="t", transport=_mock(handler)) as nv:
        with pytest.raises(StreamError) as excinfo:
            list(nv.exec_stream(1, "bash"))
    assert "backend ended" in excinfo.value.detail


def test_list_and_get_template() -> None:
    body = {
        "templates": [
            {
                "name": "python-3.12",
                "description": "Default Python sandbox",
                "visibility": "public",
                "kernel": "/kernels/bzImage",
                "rootfs": "/rootfs/python-3.12.img",
                "cmdline": "console=ttyS0 reboot=k panic=1",
                "default_vcpus": 2,
                "default_memory_mib": 1024,
                "labels": {"lang": "python"},
            }
        ]
    }

    def list_handler(request: httpx.Request) -> httpx.Response:
        assert str(request.url).endswith("/v1/templates")
        return httpx.Response(200, json=body)

    with NanoVM("http://example", api_token="t", transport=_mock(list_handler)) as nv:
        ts = nv.list_templates()
    assert len(ts) == 1
    assert ts[0].name == "python-3.12"
    assert ts[0].visibility == "public"
    assert ts[0].rootfs_kind is None
    assert ts[0].default_vcpus == 2
    assert ts[0].labels == {"lang": "python"}

    def get_handler(request: httpx.Request) -> httpx.Response:
        assert str(request.url).endswith("/v1/templates/python-3.12")
        return httpx.Response(200, json=body["templates"][0])

    with NanoVM("http://example", api_token="t", transport=_mock(get_handler)) as nv:
        t = nv.get_template("python-3.12")
    assert t.description == "Default Python sandbox"


@pytest.mark.parametrize("kind", ["block", "initramfs", "initramfs+fork-hook"])
async def test_org_template(kind: str) -> None:
    template = {
        "name": "team", "description": "", "visibility": "org", "rootfs_kind": kind,
        "kernel": "/kernel", "rootfs": "/rootfs", "cmdline": "",
    }

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/v1/templates":
            return httpx.Response(200, json={"templates": [template]})
        assert request.url.path == "/v1/templates/team"
        return httpx.Response(200, json=template)

    async with AsyncNanoVM("http://example", transport=_mock(handler)) as nv:
        item = await nv.get_template("team")
        assert item.visibility == "org"
        assert item.rootfs_kind == kind
        assert await nv.list_templates() == [item]


def test_create_vm_sends_template() -> None:
    bodies: List[dict[str, Any]] = []

    def handler(request: httpx.Request) -> httpx.Response:
        bodies.append(json.loads(request.content))
        return httpx.Response(
            200,
            json={"id": 1, "display": "vm-1", "state": "created", "endpoints": []},
        )

    with NanoVM("http://example", api_token="t", transport=_mock(handler)) as nv:
        nv.create_vm(CreateVmRequest(template="python-3.12", vcpus=4))
    assert bodies[0] == {"template": "python-3.12", "vcpus": 4}


def test_start_stop_vm_handle_204_no_content() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(204)

    with NanoVM("http://example", api_token="t", transport=_mock(handler)) as nv:
        assert nv.start_vm(1) is None
        assert nv.stop_vm(1) is None
        assert nv.destroy_vm(1) is None


@pytest.mark.asyncio
async def test_async_client_round_trips() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(200, json={"token": "t", "fork_count": 3, "fork_total_ms": 90})

    async with AsyncNanoVM(
        "http://example", api_token="t", transport=httpx.MockTransport(handler)
    ) as nv:
        r = await nv.usage()
    assert r.fork_count == 3
