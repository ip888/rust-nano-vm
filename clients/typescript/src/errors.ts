/**
 * Error types for the NanoVM SDK.
 *
 * The control plane returns `{"error": {"code": "...", "message": "..."}}`
 * with an HTTP status matching the semantic class (400/401/403/404/409/429/
 * 500/501). {@link parseError} maps those onto typed errors so SDK users can
 * `catch (e) { if (e instanceof AuthError) … }` instead of checking statuses.
 */

export class NanoVMError extends Error {
  constructor(message: string) {
    super(message);
    this.name = new.target.name;
  }
}

/**
 * Raised when `POST /v1/vms/:id/exec/stream` signals a failure.
 *
 * The control plane emits `event: error` on backend failure or when the
 * backend stream ends without a terminal `exit` frame (see
 * `crates/control-plane/src/exec_stream.rs`). The SDK propagates that as
 * this exception so callers do not treat the closed connection as a clean
 * successful completion.
 */
export class StreamError extends NanoVMError {
  readonly detail: string;
  constructor(detail: string) {
    super(`exec stream error: ${detail}`);
    this.detail = detail;
  }
}

export interface ApiErrorInit {
  statusCode: number;
  code: string;
  message: string;
  retryAfterSecs?: number;
  upgradeEndpoint?: string;
}

export class ApiError extends NanoVMError {
  readonly statusCode: number;
  readonly code: string;
  readonly apiMessage: string;
  readonly retryAfterSecs?: number;
  readonly upgradeEndpoint?: string;

  constructor(init: ApiErrorInit) {
    super(`${init.statusCode} ${init.code}: ${init.message}`);
    this.statusCode = init.statusCode;
    this.code = init.code;
    this.apiMessage = init.message;
    this.retryAfterSecs = init.retryAfterSecs;
    this.upgradeEndpoint = init.upgradeEndpoint;
  }
}

/** 401 Unauthorized or 403 Forbidden — missing, wrong, or out-of-scope bearer token. */
export class AuthError extends ApiError {}

/** 402 Payment Required — the tenant's subscription needs attention. */
export class PaymentRequired extends ApiError {}

/** 404 Not Found — the VM, snapshot, or key does not exist (or is in another org). */
export class NotFoundError extends ApiError {}

/** 409 Conflict — wrong VM state for this operation, or a snapshot-id collision. */
export class ConflictError extends ApiError {}

/** 429 Too Many Requests. `retryAfterSecs` mirrors the `Retry-After` header. */
export class RateLimited extends ApiError {}

/** 501 Not Implemented — the control plane is running without the feature this call needs. */
export class NotImplementedByServer extends ApiError {}

interface ErrorEnvelope {
  error?: {
    code?: unknown;
    message?: unknown;
    upgrade_endpoint?: unknown;
  };
}

/** Parse a non-2xx `Response` into the right typed exception. Consumes the body. */
export async function parseError(response: Response): Promise<ApiError> {
  const status = response.status;
  let code = "error";
  let message = response.statusText || "error";
  let upgradeEndpoint: string | undefined;
  try {
    const envelope = (await response.json()) as ErrorEnvelope;
    if (envelope.error) {
      if (typeof envelope.error.code === "string") code = envelope.error.code;
      if (typeof envelope.error.message === "string") message = envelope.error.message;
      if (typeof envelope.error.upgrade_endpoint === "string") {
        upgradeEndpoint = envelope.error.upgrade_endpoint;
      }
    }
  } catch {
    // Body was not JSON (e.g. a reverse proxy error page). Keep statusText.
  }
  const retryAfterHeader = response.headers.get("Retry-After");
  const retryAfterSecs = retryAfterHeader !== null ? Number.parseInt(retryAfterHeader, 10) : NaN;
  const init: ApiErrorInit = {
    statusCode: status,
    code,
    message,
    ...(Number.isFinite(retryAfterSecs) ? { retryAfterSecs } : {}),
    ...(upgradeEndpoint !== undefined ? { upgradeEndpoint } : {}),
  };
  switch (status) {
    case 401:
    case 403:
      return new AuthError(init);
    case 402:
      return new PaymentRequired(init);
    case 404:
      return new NotFoundError(init);
    case 409:
      return new ConflictError(init);
    case 429:
      return new RateLimited(init);
    case 501:
      return new NotImplementedByServer(init);
    default:
      return new ApiError(init);
  }
}
