"""Typed request and response models mirroring ``docs/openapi.json``.

The models are plain :mod:`dataclasses` for two reasons: they have no
runtime dependency (no pydantic), and the wire shape is small enough to
hand-maintain. ``_from_dict`` constructors tolerate extra fields so a
newer server does not break an older client.
"""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any, List, Literal, Mapping, Optional, Tuple, Union

VmState = Literal["created", "running", "stopped"]
NetBackend = Literal["mock", "smoltcp"]


def _opt(d: Mapping[str, Any], key: str) -> Any:
    return d.get(key)


# --------------------------------------------------------------------- requests


@dataclass
class PortForward:
    """Forward a guest TCP port to a host port.

    ``host_port`` of 0 asks the kernel to pick one — read the chosen port back
    from :attr:`VmHandle.endpoints` after :meth:`NanoVM.create_vm`.
    """

    guest_port: int
    host_address: str = "127.0.0.1"
    host_port: int = 0

    def to_json(self) -> dict[str, Any]:
        return {
            "guest_port": self.guest_port,
            "host_address": self.host_address,
            "host_port": self.host_port,
        }


@dataclass
class CreateVmRequest:
    """Body for ``POST /v1/vms``.

    Every field is optional so callers can lean on server-side defaults
    (``memory_mib=128``, ``vcpus=1``, ``net_backend=mock``).

    For either initramfs template kind, omit ``kernel``, ``rootfs``,
    ``cmdline`` and ``snapshot_dir``. The server selects the boot files.
    A viewer cannot create VMs and receives 403 before template lookup.
    Capacity and budget checks also precede lookup. At lookup, unknown
    and inaccessible names both resolve to 404 (:class:`NotFoundError`).
    """

    vcpus: Optional[int] = None
    memory_mib: Optional[int] = None
    kernel: Optional[str] = None
    rootfs: Optional[str] = None
    cmdline: Optional[str] = None
    snapshot_dir: Optional[str] = None
    vsock_cid: Optional[int] = None
    net_backend: Optional[NetBackend] = None
    port_forwards: List[PortForward] = field(default_factory=list)
    template: Optional[str] = None

    def to_json(self) -> dict[str, Any]:
        body: dict[str, Any] = {}
        if self.vcpus is not None:
            body["vcpus"] = self.vcpus
        if self.memory_mib is not None:
            body["memory_mib"] = self.memory_mib
        if self.kernel is not None:
            body["kernel"] = self.kernel
        if self.rootfs is not None:
            body["rootfs"] = self.rootfs
        if self.cmdline is not None:
            body["cmdline"] = self.cmdline
        if self.snapshot_dir is not None:
            body["snapshot_dir"] = self.snapshot_dir
        if self.vsock_cid is not None:
            body["vsock_cid"] = self.vsock_cid
        if self.net_backend is not None:
            body["net_backend"] = self.net_backend
        if self.port_forwards:
            body["port_forwards"] = [p.to_json() for p in self.port_forwards]
        if self.template is not None:
            body["template"] = self.template
        return body


# --------------------------------------------------------------------- responses


@dataclass
class VmEndpoint:
    guest_port: int
    host_address: str
    host_port: int

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> "VmEndpoint":
        return cls(
            guest_port=int(d["guest_port"]),
            host_address=str(d["host_address"]),
            host_port=int(d["host_port"]),
        )


@dataclass
class VmHandle:
    """``VmHandleDto`` from the OpenAPI spec — returned by create/get/start/stop/fork."""

    id: int
    display: str
    state: VmState
    endpoints: List[VmEndpoint]

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> "VmHandle":
        return cls(
            id=int(d["id"]),
            display=str(d["display"]),
            state=d["state"],  # type: ignore[arg-type]
            endpoints=[VmEndpoint._from_dict(e) for e in d.get("endpoints", [])],
        )


@dataclass
class VmListEntry:
    id: int
    display: str
    state: VmState
    vcpus: Optional[int] = None
    memory_mib: Optional[int] = None
    kernel_cmdline: Optional[str] = None
    snapshot_dir: Optional[str] = None

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> "VmListEntry":
        return cls(
            id=int(d["id"]),
            display=str(d["display"]),
            state=d["state"],  # type: ignore[arg-type]
            vcpus=_opt(d, "vcpus"),
            memory_mib=_opt(d, "memory_mib"),
            kernel_cmdline=_opt(d, "kernel_cmdline"),
            snapshot_dir=_opt(d, "snapshot_dir"),
        )


@dataclass
class VmListPage:
    vms: List[VmListEntry]
    next: Optional[int] = None

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> "VmListPage":
        return cls(
            vms=[VmListEntry._from_dict(v) for v in d.get("vms", [])],
            next=_opt(d, "next"),
        )


@dataclass
class ExecResponse:
    stdout: str
    stderr: str
    duration_ms: int
    exit_code: Optional[int] = None
    signal: Optional[int] = None

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> "ExecResponse":
        return cls(
            stdout=str(d.get("stdout", "")),
            stderr=str(d.get("stderr", "")),
            duration_ms=int(d.get("duration_ms", 0)),
            exit_code=_opt(d, "exit_code"),
            signal=_opt(d, "signal"),
        )


@dataclass
class FileReadResponse:
    """File contents as raw bytes. The wire representation is a JSON array
    of unsigned 8-bit integers; this dataclass surfaces that as ``bytes``
    for convenience."""

    content: bytes

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> "FileReadResponse":
        raw = d.get("content", [])
        return cls(content=bytes(int(b) & 0xFF for b in raw))


@dataclass
class FileWriteResponse:
    bytes_written: int

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> "FileWriteResponse":
        return cls(bytes_written=int(d.get("bytes", 0)))


@dataclass
class SnapshotDto:
    id: int
    display: str
    dir: Optional[str] = None

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> "SnapshotDto":
        return cls(
            id=int(d["id"]),
            display=str(d["display"]),
            dir=_opt(d, "dir"),
        )


@dataclass
class SnapshotListEntry:
    id: int
    display: str
    memory_bytes: Optional[int] = None
    vcpu_count: Optional[int] = None
    page_size: Optional[int] = None
    kernel_cmdline: Optional[str] = None

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> "SnapshotListEntry":
        return cls(
            id=int(d["id"]),
            display=str(d["display"]),
            memory_bytes=_opt(d, "memory_bytes"),
            vcpu_count=_opt(d, "vcpu_count"),
            page_size=_opt(d, "page_size"),
            kernel_cmdline=_opt(d, "kernel_cmdline"),
        )


@dataclass
class SnapshotListPage:
    snapshots: List[SnapshotListEntry]
    next: Optional[int] = None

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> "SnapshotListPage":
        return cls(
            snapshots=[SnapshotListEntry._from_dict(s) for s in d.get("snapshots", [])],
            next=_opt(d, "next"),
        )


@dataclass
class ForkResponse:
    vm: VmHandle
    fork_ms: int
    fork_count: int
    fork_total_ms: int

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> "ForkResponse":
        return cls(
            vm=VmHandle._from_dict(d["vm"]),
            fork_ms=int(d["fork_ms"]),
            fork_count=int(d["fork_count"]),
            fork_total_ms=int(d["fork_total_ms"]),
        )


@dataclass
class HealthResponse:
    ok: bool
    backend: str
    version: str
    uptime_secs: int
    started_at: str

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> "HealthResponse":
        return cls(
            ok=bool(d["ok"]),
            backend=str(d["backend"]),
            version=str(d["version"]),
            uptime_secs=int(d["uptime_secs"]),
            started_at=str(d["started_at"]),
        )


@dataclass
class UsageResponse:
    token: str
    fork_count: int
    fork_total_ms: int

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> "UsageResponse":
        return cls(
            token=str(d["token"]),
            fork_count=int(d["fork_count"]),
            fork_total_ms=int(d["fork_total_ms"]),
        )


@dataclass
class KeyEntry:
    id: str
    org: str
    created_at: str

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> "KeyEntry":
        return cls(id=str(d["id"]), org=str(d["org"]), created_at=str(d["created_at"]))


@dataclass
class IssueKeyResponse:
    """The ``token`` field is surfaced ONCE at issue time; persist it immediately."""

    token: str
    id: str
    org: str
    created_at: str

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> "IssueKeyResponse":
        return cls(
            token=str(d["token"]),
            id=str(d["id"]),
            org=str(d["org"]),
            created_at=str(d["created_at"]),
        )


# ----------------------------------------------------- high-level sandbox invoke


@dataclass
class ExecutePython:
    code: str
    snapshot: Optional[int] = None
    timeout_ms: Optional[int] = None

    def to_json(self) -> dict[str, Any]:
        body: dict[str, Any] = {"action": "execute_python", "code": self.code}
        if self.snapshot is not None:
            body["snapshot"] = self.snapshot
        if self.timeout_ms is not None:
            body["timeout_ms"] = self.timeout_ms
        return body


@dataclass
class ExecuteShell:
    command: str
    snapshot: Optional[int] = None
    timeout_ms: Optional[int] = None

    def to_json(self) -> dict[str, Any]:
        body: dict[str, Any] = {"action": "execute_shell", "command": self.command}
        if self.snapshot is not None:
            body["snapshot"] = self.snapshot
        if self.timeout_ms is not None:
            body["timeout_ms"] = self.timeout_ms
        return body


@dataclass
class ReadFile:
    path: str
    snapshot: Optional[int] = None

    def to_json(self) -> dict[str, Any]:
        body: dict[str, Any] = {"action": "read_file", "path": self.path}
        if self.snapshot is not None:
            body["snapshot"] = self.snapshot
        return body


# Alias for API symmetry with the TypeScript SDK.
ExecuteFileRead = ReadFile


@dataclass
class WriteFile:
    path: str
    content: str
    mode: Optional[int] = None
    snapshot: Optional[int] = None

    def to_json(self) -> dict[str, Any]:
        body: dict[str, Any] = {
            "action": "write_file",
            "path": self.path,
            "content": self.content,
        }
        if self.mode is not None:
            body["mode"] = self.mode
        if self.snapshot is not None:
            body["snapshot"] = self.snapshot
        return body


@dataclass
class ListFiles:
    path: str
    snapshot: Optional[int] = None

    def to_json(self) -> dict[str, Any]:
        body: dict[str, Any] = {"action": "list_files", "path": self.path}
        if self.snapshot is not None:
            body["snapshot"] = self.snapshot
        return body


SandboxAction = Union[ExecutePython, ExecuteShell, ReadFile, WriteFile, ListFiles]


@dataclass
class SandboxResult:
    stdout: str
    stderr: str
    exit_code: int
    duration_ms: int
    cold_start: bool

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> "SandboxResult":
        return cls(
            stdout=str(d.get("stdout", "")),
            stderr=str(d.get("stderr", "")),
            exit_code=int(d.get("exit_code", 0)),
            duration_ms=int(d.get("duration_ms", 0)),
            cold_start=bool(d.get("cold_start", False)),
        )


# ---------------------------------------------------- streaming exec frames


@dataclass
class StdoutFrame:
    data: bytes


@dataclass
class StderrFrame:
    data: bytes


@dataclass
class ExitFrame:
    exit_code: Optional[int]
    signal: Optional[int]
    duration_ms: int


StreamFrame = Union[StdoutFrame, StderrFrame, ExitFrame]


# Re-exported for the ``env`` argument on streaming and plain exec.
EnvPair = Tuple[str, str]


# ----------------------------------------------------------- templates


TemplateVisibility = Literal["public", "org"]
RootfsKind = Literal["block", "initramfs", "initramfs+fork-hook"]


@dataclass
class Template:
    """One entry of the control-plane template registry.

    Returned by ``GET /v1/templates`` and ``GET /v1/templates/{name}``.
    Only ``name``, ``description``, ``visibility``, ``kernel``, ``rootfs``,
    and ``cmdline`` are guaranteed by the server; the rest are present
    on newer servers or when the template overrides them.
    """

    name: str
    description: str
    visibility: TemplateVisibility
    kernel: str
    rootfs: str
    cmdline: str
    default_vcpus: Optional[int] = None
    default_memory_mib: Optional[int] = None
    base_snapshot_id: Optional[int] = None
    labels: dict[str, str] = field(default_factory=dict)
    rootfs_kind: Optional[RootfsKind] = None

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> "Template":
        # The server always sends name/description/visibility/kernel/rootfs/cmdline
        # (no skip_serializing_if on `TemplateView` for those fields in
        # crates/control-plane/src/routes.rs). Fail loudly on missing
        # required fields rather than silently coercing to "".
        return cls(
            name=str(d["name"]),
            description=str(d["description"]),
            visibility=d["visibility"],  # type: ignore[arg-type]
            kernel=str(d["kernel"]),
            rootfs=str(d["rootfs"]),
            cmdline=str(d["cmdline"]),
            default_vcpus=_opt(d, "default_vcpus"),
            default_memory_mib=_opt(d, "default_memory_mib"),
            base_snapshot_id=_opt(d, "base_snapshot_id"),
            labels=dict(d.get("labels", {})),
            rootfs_kind=_opt(d, "rootfs_kind"),
        )
