//! JSONL audit log of mutating `/v1/*` calls.
//!
//! When the operator sets the `NANOVM_AUDIT_LOG` environment variable to a
//! filesystem path, the control plane appends one JSON object per mutating
//! request (POST / PUT / PATCH / DELETE) under `/v1/*` to that file:
//!
//! ```jsonl
//! {"ts":"2026-06-22T00:00:00.123Z","method":"POST","path":"/v1/vms","status":201,"token":"tok-abcd-12"}
//! ```
//!
//! A separate opt-in v1 directory verifies history on restart. The
//! following format and rotation notes apply to legacy JSONL only.
//!
//! Properties:
//!
//! - **The raw bearer never appears.** The `token` field carries
//!   a short label for correlation. Treat audit records as sensitive.
//!   Labels can collide and do not establish identity.
//! - **Only mutating verbs are recorded.** `GET` requests are skipped: in a
//!   regulated deployment, the high-value audit trail is "who changed what",
//!   not "who looked". (Add request-id correlation if you also need access
//!   tracking.)
//! - **Layer ordering matters.** The middleware is registered *inside*
//!   `require_token` so unauthenticated requests are rejected before they
//!   reach the appender. The full request path is recovered via
//!   `OriginalUri` because `req.uri()` inside a `route_layer` on a nested
//!   sub-router has the `/v1` prefix stripped.
//! - **Write failures are best-effort.** A full disk or unwritable file
//!   logs a `tracing::error!` once per failed append and the request still
//!   completes with its real status. Losing one audit line is preferable to
//!   losing every request after the disk fills.
//! - **Rotation pattern.** The binary keeps an append handle. Rotate via
//!   `logrotate` with `copytruncate` so the inode stays stable.

mod chain;

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::{
    extract::{Extension, OriginalUri, Request},
    http::Method,
    middleware::Next,
    response::Response,
};
use serde_json::{json, Value};

use crate::error::ApiError;
use crate::request_id::RequestId;
use crate::routes::token_fingerprint;
use crate::time::rfc3339_now;

/// JSONL audit appender. Cheap to clone — wraps an `Arc<Mutex<File>>`.
///
/// When the `audit-sink` feature is compiled in AND the server binary
/// calls [`AuditLog::with_sink`], each appended record is *also* pushed
/// into a bounded mpsc channel drained by
/// [`crate::audit_sink`], which POSTs it to the configured SIEM URL.
/// Filesystem + sink are independent: either or both may be
/// configured; both are best-effort.
#[derive(Clone, Debug, Default)]
pub struct AuditLog {
    inner: Option<Arc<Mutex<File>>>,
    chain: Option<Arc<Mutex<chain::Chain>>>,
    path: Option<PathBuf>,
    #[cfg(feature = "audit-sink")]
    sink_tx: Option<tokio::sync::mpsc::Sender<Value>>,
}

impl AuditLog {
    /// Verify the complete history before opening an exclusive v1 writer.
    pub fn open_chain(root: &Path) -> std::io::Result<Self> {
        let chain = chain::Chain::open(root, true)?;
        Ok(Self {
            chain: Some(Arc::new(Mutex::new(chain))),
            path: Some(root.to_path_buf()),
            ..Self::default()
        })
    }

    /// Offline check or stopped rotation. Returns the verified tip for external retention.
    pub fn check_chain(root: &Path, rotate: bool) -> std::io::Result<(u64, String)> {
        chain::Chain::inspect(root, rotate)
    }

    /// Verify the entire local history, including any records following
    /// a separately retained nonempty v1 checkpoint. Returns the current tip.
    pub fn check_chain_from_tip(
        root: &Path,
        seq: u64,
        digest: &str,
    ) -> std::io::Result<(u64, String)> {
        chain::Chain::verify_tip(root, seq, digest)
    }

    /// Server entry point. Never fall back to legacy mode on a v1 error.
    pub fn configured() -> std::io::Result<Self> {
        let Some(root) = std::env::var_os("NANOVM_AUDIT_CHAIN_DIR") else {
            return Ok(Self::from_env());
        };
        if root.is_empty() || std::env::var_os("NANOVM_AUDIT_LOG").is_some() {
            return Err(std::io::Error::other("choose exactly one audit log format"));
        }
        Self::open_chain(Path::new(&root))
    }

    /// Disabled appender. `append` is a no-op.
    pub fn disabled() -> Self {
        Self::default()
    }

    /// Open `path` for append, creating it if it doesn't exist. Returns
    /// `Err(io)` if the path is unwritable.
    pub fn open(path: impl AsRef<Path>) -> std::io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        // Audit records do not carry raw bearer tokens (see
        // `token_fingerprint`), but they do name every org + request
        // path that mutated state. A 0600 mode keeps that metadata
        // out of reach of other UIDs on a shared host. Existing files
        // keep their current mode — the operator chose it.
        use std::os::unix::fs::OpenOptionsExt;
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&path)?;
        Ok(Self {
            inner: Some(Arc::new(Mutex::new(file))),
            chain: None,
            path: Some(path),
            #[cfg(feature = "audit-sink")]
            sink_tx: None,
        })
    }

    /// Attach a SIEM sink to an existing appender. The sender end of an
    /// mpsc channel drained by [`crate::audit_sink::spawn`]; every
    /// subsequent [`append`](Self::append) call ALSO pushes the record
    /// into that channel via `try_send` (non-blocking, drop-on-full).
    ///
    /// A sink can be attached to a disabled (no-file) appender — the
    /// pattern for a customer who wants SIEM shipping without a local
    /// JSONL trail.
    #[cfg(feature = "audit-sink")]
    pub fn with_sink(mut self, sender: tokio::sync::mpsc::Sender<Value>) -> Self {
        self.sink_tx = Some(sender);
        self
    }

    /// Build from the `NANOVM_AUDIT_LOG` environment variable. When unset
    /// or empty, returns a disabled appender. When the path can't be
    /// opened for append, logs an `ERROR` and returns a disabled appender
    /// for library callers. The server separately rejects startup with
    /// a configured file that could not be opened.
    pub fn from_env() -> Self {
        let raw = std::env::var("NANOVM_AUDIT_LOG").unwrap_or_default();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Self::disabled();
        }
        match Self::open(trimmed) {
            Ok(log) => log,
            Err(err) => {
                tracing::error!(
                    path = trimmed,
                    %err,
                    "NANOVM_AUDIT_LOG is set but the file can't be opened; \
                     continuing with the audit log disabled"
                );
                Self::disabled()
            }
        }
    }

    /// `true` when no audit destination is configured.
    pub fn is_disabled(&self) -> bool {
        #[cfg(feature = "audit-sink")]
        if self.sink_tx.is_some() {
            return false;
        }
        self.inner.is_none() && self.chain.is_none()
    }

    /// Filesystem path the appender writes to, if any.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Append a record. Both sinks (filesystem + SIEM webhook) are
    /// best-effort: a failure on either logs and drops, the caller's
    /// request still completes.
    ///
    /// Filesystem write happens synchronously under the file mutex.
    /// SIEM push is a non-blocking `try_send` into the audit-sink
    /// channel — full channel → drop with warn, so request threads
    /// never wait on a slow HTTP collector.
    pub fn append(&self, record: &Value) {
        #[cfg(feature = "audit-sink")]
        if let Some(sender) = &self.sink_tx {
            crate::audit_sink::push(sender, record.clone());
        }
        if let Some(chain) = &self.chain {
            let mut bounded;
            let record = if record
                .get("path")
                .and_then(Value::as_str)
                .is_some_and(|path| path.len() > 4096)
            {
                bounded = record.clone();
                bounded["path"] = json!("[oversized path]");
                bounded["path_truncated"] = json!(true);
                &bounded
            } else {
                record
            };
            match chain.lock() {
                Ok(mut writer) => {
                    if let Err(err) = writer.append(record) {
                        tracing::error!(%err, "v1 audit record failed, verify local storage and history");
                    }
                }
                Err(_) => tracing::error!("v1 audit lock poisoned, verify history before restart"),
            }
        }
        if let Some(file) = &self.inner {
            let mut line = match serde_json::to_vec(record) {
                Ok(bytes) => bytes,
                Err(err) => {
                    tracing::error!(%err, "audit record failed to serialize");
                    return;
                }
            };
            line.push(b'\n');
            let mut guard = match file.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            if let Err(err) = guard.write_all(&line) {
                tracing::error!(%err, "audit log append failed");
            }
        }
    }
}

fn audit_label(token: &str) -> String {
    // The normal four-character prefix would disclose a short token in full.
    if token.chars().nth(4).is_none() {
        return "redacted".to_owned();
    }
    token_fingerprint(token)
}

/// axum middleware: append one JSONL record per mutating `/v1/*` call.
///
/// Layer ordering — the call site MUST register this middleware *inside*
/// `require_token` (i.e. earlier in the `.route_layer` chain) so the audit
/// log only captures authenticated requests. Unauthenticated ones are
/// rejected by auth before they reach this middleware.
///
/// `GET` requests are skipped: the value of an audit log is "who changed
/// what", and noise from read traffic would crowd it out. If the
/// `AuditLog` extension is missing (library consumer didn't install it),
/// the middleware passes through unchanged — same degrade-gracefully shape
/// as the rate limiter and metrics.
pub async fn require_audit(
    audit: Option<Extension<AuditLog>>,
    OriginalUri(original_uri): OriginalUri,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let Some(Extension(audit)) = audit else {
        return Ok(next.run(req).await);
    };
    if audit.is_disabled() {
        return Ok(next.run(req).await);
    }
    if !is_mutating(req.method()) {
        return Ok(next.run(req).await);
    }
    let method = req.method().clone();
    let path = original_uri.path().to_owned();
    let bearer = req
        .headers()
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "));
    let token_label = bearer
        .map(audit_label)
        .unwrap_or_else(|| "anonymous".to_owned());
    // request-id is installed by the outermost middleware. If it's missing
    // (e.g. library consumer composed router differently) we still log,
    // just without the correlation field.
    let request_id = req
        .extensions()
        .get::<RequestId>()
        .map(|r| r.as_str().to_owned());
    let response = next.run(req).await;
    let status = response.status().as_u16();
    let mut record = json!({
        "ts": rfc3339_now(),
        "method": method.as_str(),
        "path": path,
        "status": status,
        "token": token_label,
    });
    if let Some(rid) = request_id {
        record["request_id"] = Value::String(rid);
    }
    audit.append(&record);
    Ok(response)
}

fn is_mutating(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use tempfile::NamedTempFile;

    // The RFC 3339 / civil-date helpers moved to `crate::time`; their
    // shape tests live there now. Tests below cover the appender itself
    // and the require_audit middleware indirectly through integration
    // tests in `tests/api.rs`.

    #[test]
    fn disabled_append_is_a_noop() {
        let log = AuditLog::disabled();
        log.append(&json!({"hello": "world"}));
        assert!(log.is_disabled());
    }

    #[cfg(feature = "audit-sink")]
    #[tokio::test]
    async fn middleware_delivers_without_a_file() {
        use tower::ServiceExt;
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let app = axum::Router::new()
            .route("/v1/example", axum::routing::post(|| async { "ok" }))
            .route_layer(axum::middleware::from_fn(require_audit))
            .layer(Extension(AuditLog::disabled().with_sink(tx)));
        let request = Request::post("/v1/example")
            .header("authorization", "Bearer abcd")
            .body(axum::body::Body::empty())
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert!(response.status().is_success());
        let event = rx.try_recv().unwrap();
        assert_eq!(event["path"], "/v1/example");
        assert_eq!(event["token"], "redacted");
        assert_eq!(event["status"], 200);
    }

    #[test]
    fn short_audit_credentials_are_redacted() {
        assert_eq!(audit_label("abcd"), "redacted");
        assert_eq!(audit_label("éééé"), "redacted");
        assert_eq!(audit_label("sample-value"), "tok-samp-12");
    }

    #[cfg(feature = "audit-sink")]
    #[test]
    fn sink_works_alone_and_survives_a_local_write_error() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let mut log = AuditLog::disabled().with_sink(tx);
        assert!(!log.is_disabled());
        let first = json!({"status": 201});
        log.append(&first);
        assert_eq!(rx.try_recv().unwrap(), first);

        let tmp = NamedTempFile::new().unwrap();
        log.inner = Some(Arc::new(Mutex::new(File::open(tmp.path()).unwrap())));
        let second = json!({"status": 204});
        log.append(&second);
        assert_eq!(rx.try_recv().unwrap(), second);
        assert_eq!(tmp.as_file().metadata().unwrap().len(), 0);
    }

    #[cfg(feature = "audit-sink")]
    #[test]
    fn saturated_sink_does_not_drop_local_records() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let tmp = NamedTempFile::new().unwrap();
        let log = AuditLog::open(tmp.path()).unwrap().with_sink(tx);
        log.append(&json!({"i": 1}));
        log.append(&json!({"i": 2}));
        assert_eq!(rx.try_recv().unwrap(), json!({"i": 1}));
        assert!(rx.try_recv().is_err());
        assert_eq!(
            std::fs::read_to_string(tmp.path()).unwrap().lines().count(),
            2
        );
    }

    #[test]
    fn append_writes_a_line() {
        let tmp = NamedTempFile::new().unwrap();
        let log = AuditLog::open(tmp.path()).unwrap();
        log.append(&json!({"a": 1}));
        log.append(&json!({"b": 2}));
        let mut s = String::new();
        std::fs::File::open(tmp.path())
            .unwrap()
            .read_to_string(&mut s)
            .unwrap();
        assert_eq!(s, "{\"a\":1}\n{\"b\":2}\n");
    }

    #[test]
    fn from_env_unset_is_disabled() {
        // SAFETY: tests don't share env across threads in cargo test default,
        // but be paranoid anyway.
        let prev = std::env::var("NANOVM_AUDIT_LOG").ok();
        std::env::remove_var("NANOVM_AUDIT_LOG");
        let log = AuditLog::from_env();
        assert!(log.is_disabled());
        if let Some(v) = prev {
            std::env::set_var("NANOVM_AUDIT_LOG", v);
        }
    }

    #[test]
    fn from_env_open_failure_disables_gracefully() {
        let prev = std::env::var("NANOVM_AUDIT_LOG").ok();
        // Path-component-as-directory hack so open() will fail without us
        // creating the path: a relative path under /proc that can't be
        // created as a regular file.
        std::env::set_var(
            "NANOVM_AUDIT_LOG",
            "/proc/this/path/cannot/possibly/exist/audit.jsonl",
        );
        let log = AuditLog::from_env();
        assert!(log.is_disabled());
        std::env::remove_var("NANOVM_AUDIT_LOG");
        if let Some(v) = prev {
            std::env::set_var("NANOVM_AUDIT_LOG", v);
        }
    }

    #[test]
    #[cfg(unix)]
    fn open_creates_file_with_mode_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.jsonl");
        let _log = AuditLog::open(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "audit log must be 0600, got {mode:o}");
    }

    #[test]
    fn is_mutating_classifies_methods() {
        assert!(is_mutating(&Method::POST));
        assert!(is_mutating(&Method::PUT));
        assert!(is_mutating(&Method::PATCH));
        assert!(is_mutating(&Method::DELETE));
        assert!(!is_mutating(&Method::GET));
        assert!(!is_mutating(&Method::HEAD));
        assert!(!is_mutating(&Method::OPTIONS));
    }
}
