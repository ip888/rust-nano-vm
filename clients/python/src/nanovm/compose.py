"""Isolated test copies of independent, image-only Compose services."""

from __future__ import annotations

import re
from collections.abc import Mapping
from contextlib import AsyncExitStack, ExitStack, asynccontextmanager, contextmanager
from typing import AsyncIterator, Iterator

from .client import AsyncNanoVM, NanoVM
from .models import ForkResponse


def _plan(project: Mapping[str, object], snapshots: Mapping[str, int]) -> dict[str, int]:
    """Validate every binding before allocating the first VM."""
    if not isinstance(project, Mapping) or set(project) != {"services"}:
        raise ValueError("only a services section is supported")
    services = project["services"]
    if not isinstance(services, Mapping) or not services:
        raise ValueError("expected a non-empty services mapping")
    plan = {}
    for name, service in services.items():
        if not isinstance(name, str) or not re.fullmatch(r"[a-zA-Z0-9._-]+", name):
            raise ValueError("invalid service name")
        if not isinstance(service, Mapping) or set(service) != {"image"}:
            raise ValueError(f"{name}: only an image is supported")
        image = service["image"]
        if not isinstance(image, str) or not re.fullmatch(r"[^\s@$]+@sha256:[0-9a-f]{64}", image):
            raise ValueError(f"{name}: pin the image by SHA-256 digest")
        snapshot = snapshots.get(image)
        if type(snapshot) is not int or not 0 < snapshot < 2**64:
            raise ValueError(f"{name}: missing or invalid trusted snapshot binding")
        plan[name] = snapshot
    return plan


@contextmanager
def fork_services(
    client: NanoVM, project: Mapping[str, object], snapshots: Mapping[str, int]
) -> Iterator[dict[str, ForkResponse]]:
    """Fork each mapped service separately and unwind acquired children in reverse order."""
    plan = _plan(project, snapshots)
    with ExitStack() as stack:
        yield {
            name: stack.enter_context(client.forked_vm(snapshot))
            for name, snapshot in plan.items()
        }


@asynccontextmanager
async def async_fork_services(
    client: AsyncNanoVM, project: Mapping[str, object], snapshots: Mapping[str, int]
) -> AsyncIterator[dict[str, ForkResponse]]:
    """Async variant with sequential acquisition and reverse-order teardown."""
    plan = _plan(project, snapshots)
    async with AsyncExitStack() as stack:
        yield {
            name: await stack.enter_async_context(client.forked_vm(snapshot))
            for name, snapshot in plan.items()
        }
