"""Lifecycle checks for independent Compose service forks."""

import httpx
import pytest

from nanovm import ApiError, AsyncNanoVM, NanoVM
from nanovm.compose import async_fork_services, fork_services

IMAGE = "example.org/catalogue@sha256:" + "a" * 64
PROJECT = {"services": {"left": {"image": IMAGE}, "right": {"image": IMAGE}}}
FORK = "/v1/snapshots/8/fork"


def transport(calls, *, fail_second=False, fail_cleanup=False):
    def handle(request):
        path = request.url.path
        calls.append(path)
        if request.method == "DELETE":
            if fail_cleanup and path == "/v1/vms/2":
                return httpx.Response(500, json={})
            return httpx.Response(204)
        assert request.method == "POST" and path == FORK
        if fail_second and len(calls) == 2:
            return httpx.Response(500, json={})
        return httpx.Response(200, json={
            "vm": {"id": len(calls), "display": "vm", "state": "running", "endpoints": []},
            "fork_ms": 9, "fork_count": len(calls), "fork_total_ms": 9 * len(calls),
        })

    return httpx.MockTransport(handle)


@pytest.mark.parametrize("bad", [
    {}, {"image": "latest"}, {"image": "bad@sha256:123"},
    {"image": "other@sha256:" + "b" * 64},
    {"image": IMAGE, "ports": ["8080"]},
    {"image": IMAGE, "environment": {"KEY": "value"}},
    {"image": IMAGE, "depends_on": ["left"]},
])
def test_preflight_entire_plan(bad):
    calls = []
    project = {"services": {"left": {"image": IMAGE}, "right": bad}}
    with NanoVM("http://test", transport=transport(calls)) as client:
        with pytest.raises(ValueError), fork_services(client, project, {IMAGE: 8}):
            pytest.fail("invalid service")
    assert not calls


@pytest.mark.parametrize("binding", [None, True, -1, 0, 2**64, "8"])
def test_invalid_snapshot_binding(binding):
    calls = []
    with NanoVM("http://test", transport=transport(calls)) as client:
        with pytest.raises(ValueError), fork_services(client, PROJECT, {IMAGE: binding}):
            pytest.fail("invalid snapshot")
    assert not calls


def test_failed_second_fork_rolls_back_first():
    calls = []
    with NanoVM("http://test", transport=transport(calls, fail_second=True)) as client:
        with pytest.raises(ApiError), fork_services(client, PROJECT, {IMAGE: 8}):
            pytest.fail("unexpected successful acquisition")
    assert calls == [FORK, FORK, "/v1/vms/1"]


def test_same_image_separate_children_teardown_even_on_failure():
    calls = []
    with NanoVM("http://test", transport=transport(calls)) as client:
        with pytest.raises(RuntimeError, match="test failed"):
            with fork_services(client, PROJECT, {IMAGE: 8}) as copies:
                assert copies["left"].vm.id != copies["right"].vm.id
                raise RuntimeError("test failed")
    assert calls == [FORK, FORK, "/v1/vms/2", "/v1/vms/1"]


async def test_async_cleanup_continues_after_delete_error():
    calls = []
    async with AsyncNanoVM("http://test", transport=transport(calls, fail_cleanup=True)) as client:
        with pytest.raises(ApiError):
            async with async_fork_services(client, PROJECT, {IMAGE: 8}) as copies:
                assert set(copies) == {"left", "right"}
    assert calls == [FORK, FORK, "/v1/vms/2", "/v1/vms/1"]
