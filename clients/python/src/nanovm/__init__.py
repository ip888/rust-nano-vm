"""NanoVM Python SDK.

Thin, typed wrapper around the control-plane REST API documented in
``docs/openapi.json``. Two surfaces are exported:

* :class:`NanoVM` — a synchronous client built on ``httpx.Client``.
* :class:`AsyncNanoVM` — an async client built on ``httpx.AsyncClient``.

Both clients cover every documented v1 route: VM lifecycle, exec, file
read/write, snapshot + fork, the high-level ``sandbox/invoke`` action,
API-key management, usage and health.

Example (sync)::

    from nanovm import NanoVM, ExecuteShell

    with NanoVM(base_url="http://127.0.0.1:8080", api_token="nv_...") as nv:
        result = nv.sandbox_invoke(ExecuteShell(command="echo hi"))
        print(result.stdout, "took", result.duration_ms, "ms")

Example (streaming exec)::

    with NanoVM(base_url="...", api_token="...") as nv:
        for frame in nv.exec_stream(vm_id=42, program="bash", args=["-c", "echo hi"]):
            print(frame)

The client only depends on ``httpx``. It never reads environment
variables of its own — pass the bearer token explicitly so it is clear
in reviews where credentials come from.
"""

from .client import AsyncNanoVM, NanoVM
from .errors import (
    ApiError,
    AuthError,
    ConflictError,
    NanoVMError,
    NotFoundError,
    NotImplementedByServer,
    PaymentRequired,
    RateLimited,
    StreamError,
)
from .models import (
    CreateVmRequest,
    ExecResponse,
    ExecuteFileRead,
    ExecutePython,
    ExecuteShell,
    ExitFrame,
    FileReadResponse,
    FileWriteResponse,
    ForkResponse,
    HealthResponse,
    IssueKeyResponse,
    KeyEntry,
    ListFiles,
    PortForward,
    ReadFile,
    RootfsKind,
    SandboxAction,
    SandboxResult,
    SnapshotDto,
    SnapshotListEntry,
    StderrFrame,
    StdoutFrame,
    StreamFrame,
    Template,
    TemplateVisibility,
    UsageResponse,
    VmEndpoint,
    VmHandle,
    VmListEntry,
    VmState,
    WriteFile,
)

__all__ = [
    "AsyncNanoVM",
    "NanoVM",
    "ApiError",
    "AuthError",
    "ConflictError",
    "NanoVMError",
    "NotFoundError",
    "NotImplementedByServer",
    "PaymentRequired",
    "RateLimited",
    "StreamError",
    "CreateVmRequest",
    "ExecResponse",
    "ExecuteFileRead",
    "ExecutePython",
    "ExecuteShell",
    "ExitFrame",
    "FileReadResponse",
    "FileWriteResponse",
    "ForkResponse",
    "HealthResponse",
    "IssueKeyResponse",
    "KeyEntry",
    "ListFiles",
    "PortForward",
    "ReadFile",
    "SandboxAction",
    "SandboxResult",
    "SnapshotDto",
    "SnapshotListEntry",
    "StderrFrame",
    "StdoutFrame",
    "StreamFrame",
    "RootfsKind",
    "Template",
    "TemplateVisibility",
    "UsageResponse",
    "VmEndpoint",
    "VmHandle",
    "VmListEntry",
    "VmState",
    "WriteFile",
]

__version__ = "0.0.1"
