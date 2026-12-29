"""Synchronous and asynchronous HTTP clients for the control plane."""

from __future__ import annotations

import base64
import json
from contextlib import asynccontextmanager, contextmanager
from typing import Any, AsyncIterator, Iterable, Iterator, List, Optional, Sequence, Tuple, Union

import httpx

from .errors import (
    ApiError,
    AuthError,
    ConflictError,
    NotFoundError,
    NotImplementedByServer,
    PaymentRequired,
    RateLimited,
    StreamError,
)
from .models import (
    CreateVmRequest,
    EnvPair,
    ExecResponse,
    ExitFrame,
    FileReadResponse,
    FileWriteResponse,
    ForkResponse,
    HealthResponse,
    IssueKeyResponse,
    KeyEntry,
    SandboxAction,
    SandboxResult,
    SnapshotDto,
    SnapshotListPage,
    StderrFrame,
    StdoutFrame,
    StreamFrame,
    Template,
    UsageResponse,
    VmHandle,
    VmListEntry,
    VmListPage,
)

DEFAULT_TIMEOUT = httpx.Timeout(30.0, connect=10.0, read=30.0, write=30.0)
USER_AGENT = "nanovm-python/0.0.1"


def _env_pairs(env: Optional[Sequence[EnvPair]]) -> List[List[str]]:
    return [[k, v] for k, v in (env or [])]


def _parse_error(response: httpx.Response) -> ApiError:
    status = response.status_code
    try:
        envelope = response.json()
        body = envelope.get("error", {}) if isinstance(envelope, dict) else {}
        code = str(body.get("code", "error"))
        message = str(body.get("message", response.text[:200]))
        upgrade_endpoint = body.get("upgrade_endpoint")
    except (ValueError, json.JSONDecodeError):
        code = "error"
        message = response.text[:200] or response.reason_phrase
        upgrade_endpoint = None
    retry_after: Optional[int] = None
    header = response.headers.get("Retry-After")
    if header is not None:
        try:
            retry_after = int(header)
        except ValueError:
            pass
    if status == 401 or status == 403:
        return AuthError(status, code, message)
    if status == 402:
        return PaymentRequired(status, code, message, upgrade_endpoint=upgrade_endpoint)
    if status == 404:
        return NotFoundError(status, code, message)
    if status == 409:
        return ConflictError(status, code, message)
    if status == 429:
        return RateLimited(status, code, message, retry_after_secs=retry_after)
    if status == 501:
        return NotImplementedByServer(status, code, message)
    return ApiError(status, code, message)


def _parse_sse_blocks(lines: Iterable[str]) -> Iterator[Tuple[str, str]]:
    """Yield ``(event_name, data)`` pairs from an SSE byte stream.

    The control plane emits ``event:`` + ``data:`` pairs separated by
    blank lines. ``data`` is always single-line in this stream (either
    base64-encoded bytes or a one-shot JSON object), so we do not
    concatenate multi-line data frames.
    """

    event = ""
    data = ""
    for raw in lines:
        line = raw.rstrip("\n").rstrip("\r")
        if line == "":
            if event or data:
                yield event, data
            event = ""
            data = ""
            continue
        if line.startswith(":"):
            # Comment / keep-alive heartbeat.
            continue
        if ":" in line:
            field_name, _, value = line.partition(":")
            if value.startswith(" "):
                value = value[1:]
        else:
            field_name, value = line, ""
        if field_name == "event":
            event = value
        elif field_name == "data":
            data = value
    if event or data:
        yield event, data


def _decode_frame(event: str, data: str) -> Optional[StreamFrame]:
    """Decode one SSE block into a stream frame.

    Raises :class:`StreamError` if the server emitted an ``error`` event —
    the contract is documented in ``crates/control-plane/src/exec_stream.rs``:
    the server emits ``event: error`` on backend failure or when the backend
    stream ends without a terminal ``exit`` frame, and clients must not
    treat that as a clean completion.
    """
    if event == "stdout":
        return StdoutFrame(data=base64.b64decode(data)) if data else StdoutFrame(data=b"")
    if event == "stderr":
        return StderrFrame(data=base64.b64decode(data)) if data else StderrFrame(data=b"")
    if event == "exit":
        payload = json.loads(data) if data else {}
        return ExitFrame(
            exit_code=payload.get("exit_code"),
            signal=payload.get("signal"),
            duration_ms=int(payload.get("duration_ms", 0)),
        )
    if event == "error":
        raise StreamError(data or "unknown exec stream error")
    return None


class _BaseClient:
    """Shared config between sync and async clients."""

    def __init__(
        self,
        base_url: str,
        *,
        api_token: Optional[str],
        timeout: Union[float, httpx.Timeout] = DEFAULT_TIMEOUT,
        user_agent: str = USER_AGENT,
    ) -> None:
        if not base_url:
            raise ValueError("base_url is required")
        self._base_url = base_url.rstrip("/")
        self._api_token = api_token
        self._timeout = timeout
        headers = {"Accept": "application/json", "User-Agent": user_agent}
        if api_token:
            headers["Authorization"] = f"Bearer {api_token}"
        self._headers = headers


class NanoVM(_BaseClient):
    """Synchronous client. Use as a context manager, or call :meth:`close`."""

    def __init__(
        self,
        base_url: str,
        *,
        api_token: Optional[str] = None,
        timeout: Union[float, httpx.Timeout] = DEFAULT_TIMEOUT,
        transport: Optional[httpx.BaseTransport] = None,
    ) -> None:
        super().__init__(base_url, api_token=api_token, timeout=timeout)
        self._client = httpx.Client(
            base_url=self._base_url,
            headers=self._headers,
            timeout=self._timeout,
            transport=transport,
        )

    # ------------------------------------------------------- lifecycle

    def close(self) -> None:
        self._client.close()

    def __enter__(self) -> "NanoVM":
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.close()

    # ------------------------------------------------------- internals

    def _request(self, method: str, path: str, **kwargs: Any) -> Any:
        response = self._client.request(method, path, **kwargs)
        if response.status_code >= 400:
            raise _parse_error(response)
        if response.status_code == 204 or not response.content:
            return None
        return response.json()

    # ------------------------------------------------------- health, usage, keys

    def health(self) -> HealthResponse:
        return HealthResponse._from_dict(self._request("GET", "/v1/health"))

    def healthz(self) -> bool:
        resp = self._client.get("/healthz")
        return resp.status_code == 200

    def usage(self) -> UsageResponse:
        return UsageResponse._from_dict(self._request("GET", "/v1/usage"))

    def list_keys(self) -> List[KeyEntry]:
        body = self._request("GET", "/v1/keys")
        return [KeyEntry._from_dict(e) for e in body.get("keys", [])]

    def issue_key(self) -> IssueKeyResponse:
        return IssueKeyResponse._from_dict(self._request("POST", "/v1/keys"))

    def revoke_key(self, key_id: str) -> None:
        self._request("DELETE", f"/v1/keys/{key_id}")

    # ------------------------------------------------------- vms

    def create_vm(self, request: Optional[CreateVmRequest] = None) -> VmHandle:
        body = (request or CreateVmRequest()).to_json()
        return VmHandle._from_dict(self._request("POST", "/v1/vms", json=body))

    def get_vm(self, vm_id: int) -> VmHandle:
        return VmHandle._from_dict(self._request("GET", f"/v1/vms/{vm_id}"))

    def list_vms(
        self, *, limit: Optional[int] = None, after: Optional[int] = None
    ) -> VmListPage:
        params: dict[str, Any] = {}
        if limit is not None:
            params["limit"] = limit
        if after is not None:
            params["after"] = after
        return VmListPage._from_dict(self._request("GET", "/v1/vms", params=params))

    def iter_vms(self, *, page_size: Optional[int] = None) -> Iterator[VmListEntry]:
        """Yield every VM the token can see, paging via the ``next`` cursor."""
        after: Optional[int] = None
        while True:
            page = self.list_vms(limit=page_size, after=after)
            for vm in page.vms:
                yield vm
            if page.next is None:
                return
            after = page.next

    def start_vm(self, vm_id: int) -> None:
        """Start a VM. The control plane returns 204 No Content on success;
        call :meth:`get_vm` afterwards if you need the updated endpoints."""
        self._request("POST", f"/v1/vms/{vm_id}/start")

    def stop_vm(self, vm_id: int) -> None:
        """Stop a VM. Returns 204 No Content on success."""
        self._request("POST", f"/v1/vms/{vm_id}/stop")

    def destroy_vm(self, vm_id: int) -> None:
        self._request("DELETE", f"/v1/vms/{vm_id}")

    def exec_vm(
        self,
        vm_id: int,
        program: str,
        *,
        args: Optional[Sequence[str]] = None,
        env: Optional[Sequence[EnvPair]] = None,
        cwd: Optional[str] = None,
        timeout_ms: Optional[int] = None,
    ) -> ExecResponse:
        body: dict[str, Any] = {"program": program}
        if args is not None:
            body["args"] = list(args)
        if env is not None:
            body["env"] = _env_pairs(env)
        if cwd is not None:
            body["cwd"] = cwd
        if timeout_ms is not None:
            body["timeout_ms"] = timeout_ms
        return ExecResponse._from_dict(self._request("POST", f"/v1/vms/{vm_id}/exec", json=body))

    def read_file(self, vm_id: int, path: str) -> FileReadResponse:
        return FileReadResponse._from_dict(
            self._request("GET", f"/v1/vms/{vm_id}/files", params={"path": path})
        )

    def write_file(
        self,
        vm_id: int,
        path: str,
        content: Union[bytes, bytearray, memoryview, str],
        *,
        mode: Optional[int] = None,
    ) -> FileWriteResponse:
        if isinstance(content, str):
            content = content.encode("utf-8")
        body: dict[str, Any] = {"path": path, "content": list(bytes(content))}
        if mode is not None:
            body["mode"] = mode
        return FileWriteResponse._from_dict(
            self._request("POST", f"/v1/vms/{vm_id}/files", json=body)
        )

    def exec_stream(
        self,
        vm_id: int,
        program: str,
        *,
        args: Optional[Sequence[str]] = None,
        env: Optional[Sequence[EnvPair]] = None,
        cwd: Optional[str] = None,
        timeout_ms: Optional[int] = None,
    ) -> Iterator[StreamFrame]:
        """Stream stdout/stderr frames from a guest exec.

        Yields :class:`StdoutFrame`, :class:`StderrFrame`, and finally
        exactly one :class:`ExitFrame`. The connection is closed on
        generator return or ``close()``.
        """
        body: dict[str, Any] = {"program": program}
        if args is not None:
            body["args"] = list(args)
        if env is not None:
            body["env"] = _env_pairs(env)
        if cwd is not None:
            body["cwd"] = cwd
        if timeout_ms is not None:
            body["timeout_ms"] = timeout_ms
        return self._exec_stream_impl(vm_id, body)

    def _exec_stream_impl(self, vm_id: int, body: dict[str, Any]) -> Iterator[StreamFrame]:
        with self._client.stream(
            "POST",
            f"/v1/vms/{vm_id}/exec/stream",
            json=body,
            headers={"Accept": "text/event-stream"},
            # SSE streams are long-lived; disable the read-timeout for this call only.
            timeout=httpx.Timeout(None, connect=10.0, write=30.0),
        ) as response:
            if response.status_code >= 400:
                response.read()
                raise _parse_error(response)
            for event, data in _parse_sse_blocks(response.iter_lines()):
                frame = _decode_frame(event, data)
                if frame is not None:
                    yield frame

    # ------------------------------------------------------- snapshots & forks

    def snapshot_vm(self, vm_id: int, *, to_dir: Optional[str] = None) -> SnapshotDto:
        body: dict[str, Any] = {}
        if to_dir is not None:
            body["to_dir"] = to_dir
        return SnapshotDto._from_dict(
            self._request("POST", f"/v1/vms/{vm_id}/snapshot", json=body)
        )

    def list_snapshots(
        self, *, limit: Optional[int] = None, after: Optional[int] = None
    ) -> SnapshotListPage:
        params: dict[str, Any] = {}
        if limit is not None:
            params["limit"] = limit
        if after is not None:
            params["after"] = after
        return SnapshotListPage._from_dict(self._request("GET", "/v1/snapshots", params=params))

    def delete_snapshot(self, snapshot_id: int) -> None:
        self._request("DELETE", f"/v1/snapshots/{snapshot_id}")

    def restore_snapshot(self, snapshot_id: int) -> VmHandle:
        return VmHandle._from_dict(
            self._request("POST", f"/v1/snapshots/{snapshot_id}/restore")
        )

    def fork_snapshot(self, snapshot_id: int) -> ForkResponse:
        return ForkResponse._from_dict(
            self._request("POST", f"/v1/snapshots/{snapshot_id}/fork")
        )

    @contextmanager
    def forked_vm(self, snapshot_id: int) -> Iterator[ForkResponse]:
        """Fork for one scope. Delete only the child on exit, including test failures."""
        fork = self.fork_snapshot(snapshot_id)
        child_id = fork.vm.id
        try:
            yield fork
        finally:
            self.destroy_vm(child_id)

    # ------------------------------------------------------- high-level sandbox

    def list_templates(self) -> List[Template]:
        """List the sandbox templates the caller's org can see.

        A template's ``visibility`` is either ``public`` (every org) or
        ``private`` (owning org only). Unknown names and out-of-tenancy
        names both return 404 from :meth:`get_template`.
        """
        body = self._request("GET", "/v1/templates")
        return [Template._from_dict(t) for t in (body or {}).get("templates", [])]

    def get_template(self, name: str) -> Template:
        return Template._from_dict(self._request("GET", f"/v1/templates/{name}"))

    def sandbox_invoke(self, action: SandboxAction) -> SandboxResult:
        """Fork from a snapshot, run the action, return the result.

        The target snapshot is ``action.snapshot`` or, if unset, the
        server-side default (``NANOVM_SANDBOX_SNAPSHOT_ID``). The host
        VM is recycled to a warm pool on success for the next call.
        """
        return SandboxResult._from_dict(
            self._request("POST", "/v1/sandbox/invoke", json=action.to_json())
        )


# ---------------------------------------------------------------- async variant


class AsyncNanoVM(_BaseClient):
    """Async counterpart to :class:`NanoVM`. Same route coverage.

    Use as an async context manager::

        async with AsyncNanoVM(base_url="...", api_token="...") as nv:
            r = await nv.sandbox_invoke(ExecuteShell(command="echo hi"))
    """

    def __init__(
        self,
        base_url: str,
        *,
        api_token: Optional[str] = None,
        timeout: Union[float, httpx.Timeout] = DEFAULT_TIMEOUT,
        transport: Optional[httpx.AsyncBaseTransport] = None,
    ) -> None:
        super().__init__(base_url, api_token=api_token, timeout=timeout)
        self._client = httpx.AsyncClient(
            base_url=self._base_url,
            headers=self._headers,
            timeout=self._timeout,
            transport=transport,
        )

    async def aclose(self) -> None:
        await self._client.aclose()

    async def __aenter__(self) -> "AsyncNanoVM":
        return self

    async def __aexit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        await self.aclose()

    async def _request(self, method: str, path: str, **kwargs: Any) -> Any:
        response = await self._client.request(method, path, **kwargs)
        if response.status_code >= 400:
            raise _parse_error(response)
        if response.status_code == 204 or not response.content:
            return None
        return response.json()

    async def health(self) -> HealthResponse:
        return HealthResponse._from_dict(await self._request("GET", "/v1/health"))

    async def healthz(self) -> bool:
        resp = await self._client.get("/healthz")
        return resp.status_code == 200

    async def usage(self) -> UsageResponse:
        return UsageResponse._from_dict(await self._request("GET", "/v1/usage"))

    async def list_keys(self) -> List[KeyEntry]:
        body = await self._request("GET", "/v1/keys")
        return [KeyEntry._from_dict(e) for e in body.get("keys", [])]

    async def issue_key(self) -> IssueKeyResponse:
        return IssueKeyResponse._from_dict(await self._request("POST", "/v1/keys"))

    async def revoke_key(self, key_id: str) -> None:
        await self._request("DELETE", f"/v1/keys/{key_id}")

    async def create_vm(self, request: Optional[CreateVmRequest] = None) -> VmHandle:
        body = (request or CreateVmRequest()).to_json()
        return VmHandle._from_dict(await self._request("POST", "/v1/vms", json=body))

    async def get_vm(self, vm_id: int) -> VmHandle:
        return VmHandle._from_dict(await self._request("GET", f"/v1/vms/{vm_id}"))

    async def list_vms(
        self, *, limit: Optional[int] = None, after: Optional[int] = None
    ) -> VmListPage:
        params: dict[str, Any] = {}
        if limit is not None:
            params["limit"] = limit
        if after is not None:
            params["after"] = after
        return VmListPage._from_dict(await self._request("GET", "/v1/vms", params=params))

    async def iter_vms(
        self, *, page_size: Optional[int] = None
    ) -> AsyncIterator[VmListEntry]:
        after: Optional[int] = None
        while True:
            page = await self.list_vms(limit=page_size, after=after)
            for vm in page.vms:
                yield vm
            if page.next is None:
                return
            after = page.next

    async def start_vm(self, vm_id: int) -> None:
        await self._request("POST", f"/v1/vms/{vm_id}/start")

    async def stop_vm(self, vm_id: int) -> None:
        await self._request("POST", f"/v1/vms/{vm_id}/stop")

    async def destroy_vm(self, vm_id: int) -> None:
        await self._request("DELETE", f"/v1/vms/{vm_id}")

    async def exec_vm(
        self,
        vm_id: int,
        program: str,
        *,
        args: Optional[Sequence[str]] = None,
        env: Optional[Sequence[EnvPair]] = None,
        cwd: Optional[str] = None,
        timeout_ms: Optional[int] = None,
    ) -> ExecResponse:
        body: dict[str, Any] = {"program": program}
        if args is not None:
            body["args"] = list(args)
        if env is not None:
            body["env"] = _env_pairs(env)
        if cwd is not None:
            body["cwd"] = cwd
        if timeout_ms is not None:
            body["timeout_ms"] = timeout_ms
        return ExecResponse._from_dict(
            await self._request("POST", f"/v1/vms/{vm_id}/exec", json=body)
        )

    async def read_file(self, vm_id: int, path: str) -> FileReadResponse:
        return FileReadResponse._from_dict(
            await self._request("GET", f"/v1/vms/{vm_id}/files", params={"path": path})
        )

    async def write_file(
        self,
        vm_id: int,
        path: str,
        content: Union[bytes, bytearray, memoryview, str],
        *,
        mode: Optional[int] = None,
    ) -> FileWriteResponse:
        if isinstance(content, str):
            content = content.encode("utf-8")
        body: dict[str, Any] = {"path": path, "content": list(bytes(content))}
        if mode is not None:
            body["mode"] = mode
        return FileWriteResponse._from_dict(
            await self._request("POST", f"/v1/vms/{vm_id}/files", json=body)
        )

    async def exec_stream(
        self,
        vm_id: int,
        program: str,
        *,
        args: Optional[Sequence[str]] = None,
        env: Optional[Sequence[EnvPair]] = None,
        cwd: Optional[str] = None,
        timeout_ms: Optional[int] = None,
    ) -> AsyncIterator[StreamFrame]:
        body: dict[str, Any] = {"program": program}
        if args is not None:
            body["args"] = list(args)
        if env is not None:
            body["env"] = _env_pairs(env)
        if cwd is not None:
            body["cwd"] = cwd
        if timeout_ms is not None:
            body["timeout_ms"] = timeout_ms
        async with self._client.stream(
            "POST",
            f"/v1/vms/{vm_id}/exec/stream",
            json=body,
            headers={"Accept": "text/event-stream"},
            timeout=httpx.Timeout(None, connect=10.0, write=30.0),
        ) as response:
            if response.status_code >= 400:
                await response.aread()
                raise _parse_error(response)
            # httpx's async aiter_lines yields line-by-line; re-use the
            # same SSE block parser by buffering into a plain generator.
            lines: List[str] = []

            async def _drain() -> AsyncIterator[Tuple[str, str]]:
                async for line in response.aiter_lines():
                    lines.append(line)
                    # Flush completed blocks whenever we see a blank line.
                    if line == "":
                        for pair in _parse_sse_blocks(lines):
                            yield pair
                        lines.clear()
                # Flush any trailing block without a terminating blank line.
                if lines:
                    for pair in _parse_sse_blocks(lines + [""]):
                        yield pair

            async for event, data in _drain():
                frame = _decode_frame(event, data)
                if frame is not None:
                    yield frame

    async def snapshot_vm(self, vm_id: int, *, to_dir: Optional[str] = None) -> SnapshotDto:
        body: dict[str, Any] = {}
        if to_dir is not None:
            body["to_dir"] = to_dir
        return SnapshotDto._from_dict(
            await self._request("POST", f"/v1/vms/{vm_id}/snapshot", json=body)
        )

    async def list_snapshots(
        self, *, limit: Optional[int] = None, after: Optional[int] = None
    ) -> SnapshotListPage:
        params: dict[str, Any] = {}
        if limit is not None:
            params["limit"] = limit
        if after is not None:
            params["after"] = after
        return SnapshotListPage._from_dict(
            await self._request("GET", "/v1/snapshots", params=params)
        )

    async def delete_snapshot(self, snapshot_id: int) -> None:
        await self._request("DELETE", f"/v1/snapshots/{snapshot_id}")

    async def restore_snapshot(self, snapshot_id: int) -> VmHandle:
        return VmHandle._from_dict(
            await self._request("POST", f"/v1/snapshots/{snapshot_id}/restore")
        )

    async def fork_snapshot(self, snapshot_id: int) -> ForkResponse:
        return ForkResponse._from_dict(
            await self._request("POST", f"/v1/snapshots/{snapshot_id}/fork")
        )

    @asynccontextmanager
    async def forked_vm(self, snapshot_id: int) -> AsyncIterator[ForkResponse]:
        """Fork for one scope. Delete only the child on exit, including test failures."""
        fork = await self.fork_snapshot(snapshot_id)
        child_id = fork.vm.id
        try:
            yield fork
        finally:
            await self.destroy_vm(child_id)

    async def list_templates(self) -> List[Template]:
        body = await self._request("GET", "/v1/templates")
        return [Template._from_dict(t) for t in (body or {}).get("templates", [])]

    async def get_template(self, name: str) -> Template:
        return Template._from_dict(await self._request("GET", f"/v1/templates/{name}"))

    async def sandbox_invoke(self, action: SandboxAction) -> SandboxResult:
        return SandboxResult._from_dict(
            await self._request("POST", "/v1/sandbox/invoke", json=action.to_json())
        )


