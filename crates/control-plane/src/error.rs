//! HTTP error envelope.
//!
//! Every failure mode — including extractor rejections (malformed JSON
//! bodies, non-numeric path ids) and errors surfaced by the hypervisor —
//! renders with the same JSON shape:
//!
//! ```json
//! { "error": { "code": "bad_request", "message": "..." } }
//! ```
//!
//! `code` is stable and safe to match on; `message` is a human-readable
//! detail that may change between releases.
//!
//! # G12 — generic 404 body
//!
//! Every 404 response on the public API renders a single wire shape
//! regardless of the underlying cause (unknown VM, unknown snapshot,
//! snapshot missing from the durable store, API key id unknown,
//! cross-org lookup against a resource owned by another tenant):
//!
//! ```json
//! { "error": { "code": "not_found", "message": "resource not found" } }
//! ```
//!
//! The specific internal reason (e.g. `unknown_vm`, `unknown_snapshot`,
//! `snapshot_not_in_store`) is logged at the call site so operators can
//! still tell these apart in server logs. The wire never distinguishes
//! them, so a caller fishing for ids on routes they don't own cannot
//! use the 404 body as an existence oracle. Closes G12 from
//! `docs/threat-model.md`.

use axum::{
    extract::rejection::{JsonRejection, PathRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;
use vm_core::VmError;

/// Error returned from a handler.
#[derive(Debug)]
pub(crate) enum ApiError {
    /// Failure surfaced by the hypervisor backend.
    Vm(VmError),
    /// The request body failed JSON decoding (malformed JSON, wrong shape,
    /// wrong content-type).
    BadJson(JsonRejection),
    /// A URL path segment failed to parse into the expected type (e.g. a
    /// non-numeric `:id`).
    BadPath(PathRejection),
    /// The request lacked a valid bearer token. The `String` is the reason
    /// (surfaced to the client in `message`).
    Unauthorized(String),
    /// The caller authenticated successfully but is forbidden from
    /// touching the addressed resource. Used for cross-org access on
    /// VMs / snapshots / etc. Renders as 403 with a caller-supplied
    /// stable code.
    Forbidden {
        /// Stable machine-readable code (e.g. `"cross_org"`).
        code: &'static str,
        /// Human-readable detail surfaced to the client.
        message: String,
    },
    /// The server is misconfigured in a way the client can't fix (e.g. a
    /// required `axum::Extension` was not installed at startup). Surfaced as
    /// 500 with code "internal" — the message is intended for the operator
    /// reading server logs, not for end-user diagnosis.
    Internal(&'static str),
    /// Generic "client error" envelope a handler can synthesize when it
    /// parses the request body itself (bypassing axum's JSON extractor).
    /// Renders as 400 with `code: "bad_request"`.
    Bad(String),
    /// Per-token quota exceeded. Renders as 429 with the `Retry-After`
    /// header set to `retry_after_secs` and the structured envelope
    /// `{ error: { code, message } }`.
    TooManyRequests {
        /// Stable machine-readable code (e.g. `"fork_quota_exceeded"`).
        code: &'static str,
        /// Human-readable detail surfaced to the client.
        message: String,
        /// Seconds the client should wait before retrying.
        retry_after_secs: u64,
    },
    /// Subscription is dunning-blocked (past_due / unpaid / canceled
    /// past the grace window). Renders as 402 Payment Required with an
    /// extended envelope:
    /// `{ error: { code, message, upgrade_endpoint } }`. Clients redirect
    /// the user to `upgrade_endpoint` (relative API path — call it with
    /// the caller's bearer to receive a live Stripe portal URL).
    ///
    /// Feature-gated because the `check_dunning_or_402` construction
    /// site is itself billing-only; without the gate the variant is
    /// dead on default builds.
    #[cfg(feature = "billing")]
    PaymentRequired {
        /// Stable machine-readable code. Currently only one value is
        /// emitted: `"subscription_delinquent"` (see
        /// `check_dunning_or_402`). Kept as a `&'static str` so a future
        /// finer-grained mapping (e.g. `"subscription_past_due"` vs
        /// `"..._canceled"`) can add variants without changing the
        /// wire shape.
        code: &'static str,
        /// Human-readable detail surfaced to the client.
        message: String,
        /// Relative API path the client should hit to obtain a live
        /// billing-portal URL (`/v1/billing/portal`). Server-relative so
        /// the client already knows how to authenticate against it.
        upgrade_endpoint: &'static str,
    },
    /// Endpoint or feature isn't supported on this deployment (no
    /// snapshot store configured, backend doesn't know how to do X,
    /// etc.). Renders as 501 with a caller-supplied stable code.
    Unsupported {
        /// Stable machine-readable code (e.g. `"storage_unsupported"`).
        code: &'static str,
        /// Human-readable detail surfaced to the client.
        message: String,
    },
    /// Resource not found. The caller-supplied `code` is preserved
    /// as an operator-only `detail_code` log field. **On the wire,
    /// every `NotFound` renders as the generic G12 envelope
    /// `{"error":{"code":"not_found","message":"resource not found"}}`
    /// — callers can NOT distinguish `snapshot_not_in_store` from
    /// `unknown_snapshot` or `cross_org` from the response body.**
    NotFound {
        /// Stable machine-readable code.
        code: &'static str,
        /// Human-readable detail surfaced to the client.
        message: String,
    },
    /// The requested operation would overwrite immutable durable state.
    Conflict {
        /// Stable machine-readable code.
        code: &'static str,
        /// Human-readable detail.
        message: String,
    },
    /// Internal failure with a dynamic message (failed background
    /// task, IO error during durable-store interaction, …). Renders
    /// as 500 with code `"internal"`. The static-message variant
    /// [`ApiError::Internal`] stays for operator-facing constants.
    InternalDyn(String),
}

impl From<VmError> for ApiError {
    fn from(e: VmError) -> Self {
        Self::Vm(e)
    }
}

impl From<JsonRejection> for ApiError {
    fn from(e: JsonRejection) -> Self {
        Self::BadJson(e)
    }
}

impl From<PathRejection> for ApiError {
    fn from(e: PathRejection) -> Self {
        Self::BadPath(e)
    }
}

#[derive(Serialize)]
struct ErrorEnvelope<'a> {
    error: ErrorBody<'a>,
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    code: &'a str,
    message: String,
}

#[cfg(feature = "billing")]
#[derive(Serialize)]
struct PaymentRequiredBody<'a> {
    code: &'a str,
    message: String,
    /// Relative API path the client should hit to obtain a live
    /// billing-portal URL. Serialised alongside the standard `code` +
    /// `message` — extending the envelope for the dunning case only.
    upgrade_endpoint: &'a str,
}

#[cfg(feature = "billing")]
#[derive(Serialize)]
struct PaymentRequiredEnvelope<'a> {
    error: PaymentRequiredBody<'a>,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        // 429 needs a Retry-After header in addition to the JSON envelope, so
        // build it directly rather than going through the (status, body) path.
        if let ApiError::TooManyRequests {
            code,
            message,
            retry_after_secs,
        } = self
        {
            let body = Json(ErrorEnvelope {
                error: ErrorBody { code, message },
            });
            let mut resp = (StatusCode::TOO_MANY_REQUESTS, body).into_response();
            if let Ok(v) = retry_after_secs.to_string().parse() {
                resp.headers_mut().insert("retry-after", v);
            }
            return resp;
        }
        // 402 uses an extended body carrying `upgrade_endpoint`.
        #[cfg(feature = "billing")]
        if let ApiError::PaymentRequired {
            code,
            message,
            upgrade_endpoint,
        } = self
        {
            let body = Json(PaymentRequiredEnvelope {
                error: PaymentRequiredBody {
                    code,
                    message,
                    upgrade_endpoint,
                },
            });
            return (StatusCode::PAYMENT_REQUIRED, body).into_response();
        }
        let (status, code, message) = match self {
            ApiError::Vm(e) => {
                let detail = e.to_string();
                match e {
                    // G12: collapse every 404-shaped reason to the
                    // generic wire envelope so a caller cannot use
                    // the response body as an existence oracle.
                    // Keep the specific detail in logs only.
                    VmError::UnknownVm(_) | VmError::UnknownSnapshot(_) => {
                        tracing::info!(reason = %detail, "rendering 404 as generic not_found (G12)");
                        (
                            StatusCode::NOT_FOUND,
                            "not_found",
                            "resource not found".to_owned(),
                        )
                    }
                    VmError::InvalidTransition { .. } => {
                        (StatusCode::CONFLICT, "invalid_transition", detail)
                    }
                    VmError::Unsupported(_) => (StatusCode::NOT_IMPLEMENTED, "unsupported", detail),
                    VmError::Backend(_) => (StatusCode::INTERNAL_SERVER_ERROR, "backend", detail),
                    // `VmError` is #[non_exhaustive]; any future variant falls
                    // back to 500 until we add a dedicated mapping.
                    _ => (StatusCode::INTERNAL_SERVER_ERROR, "internal", detail),
                }
            }
            ApiError::BadJson(rej) => (rej.status(), "bad_request", rej.body_text()),
            ApiError::BadPath(rej) => (rej.status(), "bad_request", rej.body_text()),
            ApiError::Unauthorized(msg) => (StatusCode::UNAUTHORIZED, "unauthorized", msg),
            ApiError::Forbidden { code, message } => (StatusCode::FORBIDDEN, code, message),
            ApiError::Internal(msg) => (StatusCode::INTERNAL_SERVER_ERROR, "internal", msg.into()),
            ApiError::InternalDyn(msg) => (StatusCode::INTERNAL_SERVER_ERROR, "internal", msg),
            ApiError::Bad(msg) => (StatusCode::BAD_REQUEST, "bad_request", msg),
            ApiError::Unsupported { code, message } => (StatusCode::NOT_IMPLEMENTED, code, message),
            // G12: every 404 renders the same body across resources.
            // The `code` the caller supplied at the error site is
            // preserved as a `detail_reason` log field only.
            ApiError::NotFound { code, message } => {
                tracing::info!(
                    detail_code = code,
                    detail_message = %message,
                    "rendering 404 as generic not_found (G12)"
                );
                (
                    StatusCode::NOT_FOUND,
                    "not_found",
                    "resource not found".to_owned(),
                )
            }
            ApiError::Conflict { code, message } => (StatusCode::CONFLICT, code, message),
            ApiError::TooManyRequests { .. } => {
                unreachable!("TooManyRequests handled above with Retry-After header")
            }
            #[cfg(feature = "billing")]
            ApiError::PaymentRequired { .. } => {
                unreachable!("PaymentRequired handled above with extended envelope")
            }
        };
        let body = Json(ErrorEnvelope {
            error: ErrorBody { code, message },
        });
        (status, body).into_response()
    }
}
