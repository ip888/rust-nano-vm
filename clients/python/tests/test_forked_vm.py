"""Child ownership and teardown across synchronous and asynchronous scopes."""

import asyncio

import httpx
import pytest

from nanovm import ApiError, AsyncNanoVM, NanoVM


def transport(calls, *, create_status=200, delete_status=204):
    def handle(request):
        calls.append((request.method, request.url.path))
        if request.method == "POST" and create_status == 200:
            return httpx.Response(200, json={
                "vm": {"id": 9, "display": "child", "state": "running", "endpoints": []},
                "fork_ms": 8, "fork_count": 1, "fork_total_ms": 8,
            })
        status = create_status if request.method == "POST" else delete_status
        return httpx.Response(status) if status == 204 else httpx.Response(status, json={})

    return httpx.MockTransport(handle)


CREATE = ("POST", "/v1/snapshots/5/fork")
DELETE = ("DELETE", "/v1/vms/9")


def test_teardown_owns_original_child():
    calls = []
    with NanoVM("http://test", transport=transport(calls)) as nv:
        with nv.forked_vm(5) as fork:
            assert fork.fork_ms == 8
            assert calls == [CREATE]
            fork.vm.id = 42
        assert calls == [CREATE, DELETE]


def test_teardown_after_failure():
    calls = []
    with NanoVM("http://test", transport=transport(calls)) as nv:
        with pytest.raises(AssertionError, match="guest failed"), nv.forked_vm(5):
            raise AssertionError("guest failed")
    assert calls == [CREATE, DELETE]


def test_fork_failure_does_not_delete():
    calls = []
    with NanoVM("http://test", transport=transport(calls, create_status=500)) as nv:
        with pytest.raises(ApiError), nv.forked_vm(5):
            pytest.fail("unexpected child")
    assert calls == [CREATE]


async def test_async_delete_error_propagates():
    calls = []
    async with AsyncNanoVM("http://test", transport=transport(calls, delete_status=500)) as nv:
        with pytest.raises(ApiError):
            async with nv.forked_vm(5) as fork:
                assert fork.vm.id == 9
    assert calls == [CREATE, DELETE]


async def test_cancelled_test_still_deletes():
    calls = []
    ready = asyncio.Event()

    async def run(nv):
        async with nv.forked_vm(5):
            ready.set()
            await asyncio.Event().wait()

    async with AsyncNanoVM("http://test", transport=transport(calls)) as nv:
        task = asyncio.create_task(run(nv))
        await asyncio.wait_for(ready.wait(), timeout=2)
        task.cancel()
        with pytest.raises(asyncio.CancelledError):
            await task
    assert calls == [CREATE, DELETE]
