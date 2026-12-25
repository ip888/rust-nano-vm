"""Exception hierarchy for the NanoVM SDK.

The control plane returns errors as ``{"error": {"code": "...", "message": "..."}}``
with an HTTP status matching the semantic class (400/401/403/404/409/429/500/501).
:func:`raise_for_response` maps those onto typed exceptions so SDK users can
``except AuthError`` instead of inspecting status codes.
"""

from __future__ import annotations

from typing import Optional


class NanoVMError(Exception):
    """Base class for every SDK-raised error."""


class StreamError(NanoVMError):
    """The ``/v1/vms/:id/exec/stream`` SSE endpoint signalled a failure.

    Raised when the control plane emits an ``event: error`` frame (backend
    failure, or the backend stream ended without a terminal ``exit`` event).
    :attr:`detail` carries the server-supplied message.
    """

    def __init__(self, detail: str) -> None:
        super().__init__(f"exec stream error: {detail}")
        self.detail = detail


class ApiError(NanoVMError):
    """The control plane returned a non-2xx response with an error envelope."""

    def __init__(
        self,
        status_code: int,
        code: str,
        message: str,
        *,
        retry_after_secs: Optional[int] = None,
        upgrade_endpoint: Optional[str] = None,
    ) -> None:
        super().__init__(f"{status_code} {code}: {message}")
        self.status_code = status_code
        self.code = code
        self.message = message
        self.retry_after_secs = retry_after_secs
        self.upgrade_endpoint = upgrade_endpoint


class AuthError(ApiError):
    """401 Unauthorized or 403 Forbidden — the bearer token is missing, wrong, or out of scope."""


class NotFoundError(ApiError):
    """404 Not Found — the VM, snapshot, or key id does not exist (or is in another org)."""


class RateLimited(ApiError):
    """429 Too Many Requests. ``retry_after_secs`` mirrors the ``Retry-After`` header."""


class PaymentRequired(ApiError):
    """402 Payment Required — the tenant's subscription needs attention. ``upgrade_endpoint``
    is the relative path to fetch a live billing-portal URL from, when billing is enabled."""


class ConflictError(ApiError):
    """409 Conflict — the VM is in the wrong state for this operation (e.g. snapshot on a VM
    that is not running), or a snapshot import collides with an existing id."""


class NotImplementedByServer(ApiError):
    """501 Not Implemented — the control plane is running without the feature this call needs
    (for example, no :class:`SnapshotStore` is configured and ``/snapshots/:id/export`` is
    therefore disabled)."""
