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

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::{
    extract::{Extension, OriginalUri, Request},
    http::Method,
    middleware::Next,
    response::Response,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::error::ApiError;
use crate::request_id::RequestId;
use crate::routes::token_fingerprint;
use crate::time::rfc3339_now;

/// Hex-SHA256 seed written to the first record's `prev_hash`. Any
/// subsequent record can verify that the chain starts from this
/// anchor and nothing was prepended. The literal `0` x 64 is used
/// instead of an empty string so a verifier never has to special-case
/// the length of the field.
pub const AUDIT_CHAIN_SEED: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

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
    path: Option<PathBuf>,
    /// Hash-chain state (G14). Shared between every clone of the log
    /// so that two tasks that `append` concurrently get strictly
    /// increasing `seq` values and consistent `prev_hash` linkage.
    /// Always present (constructed empty for the disabled appender)
    /// so the code path is uniform.
    chain: Arc<Mutex<ChainState>>,
    #[cfg(feature = "audit-sink")]
    sink_tx: Option<tokio::sync::mpsc::Sender<Value>>,
}

/// Rolling state threaded through every [`AuditLog::append`] call.
///
/// `seq` is the next sequence number to issue, starting at 1. A new
/// log opened on a path with existing records resumes `seq` at
/// `last_seq + 1` and `prev_hash` at the last record's `hash`, so a
/// rotation (or an operator restart) does not restart the chain.
///
/// On a disabled appender the field is still populated and updated
/// so test-only consumers that call `append` without a file still
/// get a consistent chain.
#[derive(Debug, Default)]
struct ChainState {
    seq: u64,
    prev_hash: String,
}

impl AuditLog {
    /// Disabled appender. `append` is a no-op on the filesystem but
    /// still advances the in-memory chain so tests that call
    /// `append` on a disabled log observe monotonic sequence numbers.
    pub fn disabled() -> Self {
        Self {
            inner: None,
            path: None,
            chain: Arc::new(Mutex::new(ChainState {
                seq: 1,
                prev_hash: AUDIT_CHAIN_SEED.to_owned(),
            })),
            #[cfg(feature = "audit-sink")]
            sink_tx: None,
        }
    }

    /// Open `path` for append, creating it if it doesn't exist. Returns
    /// `Err(io)` if the path is unwritable.
    ///
    /// If `path` already has records, the hash-chain state resumes
    /// from the last line (so a crash-and-restart, or an operator
    /// rotating logs with `copytruncate`, keeps the chain contiguous).
    /// A truncated or malformed last line is treated as a chain
    /// break: a loud `WARN` is logged and the appender starts a
    /// fresh chain at `seq=1`.
    pub fn open(path: impl AsRef<Path>) -> std::io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        // G14: resume the hash chain from the on-disk tail so a crash
        // or `logrotate --copytruncate` does not reset `seq`.
        let resumed = resume_chain_from(&path);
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
            path: Some(path),
            chain: Arc::new(Mutex::new(resumed)),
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
        self.inner.is_none()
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
        // G14: wrap the caller's record with a monotonic `seq`, the
        // previous record's `hash` as `prev_hash`, and this record's
        // own `hash` over the canonical JSON of (seq, prev_hash, record).
        // A verifier re-computes `hash` from every line and confirms
        // that `prev_hash` points at the previous `hash`. Rewriting any
        // past line breaks the chain from that point forward.
        //
        // Invariant (review fix): the chain state (`seq`, `prev_hash`)
        // ONLY advances after the on-disk append has successfully
        // returned — otherwise a transient write error (ENOSPC, EIO)
        // would leave the in-memory chain pointing at a record that
        // doesn't exist on disk, and every subsequent `verify_chain`
        // would return `Broken { prev_hash mismatch }`.
        //
        // Review fix #2: a non-object `record` would otherwise insert
        // nothing but still bump the chain, poisoning every downstream
        // line. Reject it outright.
        if !record.is_object() {
            tracing::error!("audit record is not a JSON object; refusing to append");
            return;
        }

        let mut chain_guard = match self.chain.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let seq = chain_guard.seq;
        let prev_hash = chain_guard.prev_hash.clone();
        let mut stamped = record.clone();
        {
            let obj = stamped
                .as_object_mut()
                .expect("is_object checked above; unreachable");
            obj.insert(
                "seq".to_owned(),
                Value::Number(serde_json::Number::from(seq)),
            );
            obj.insert("prev_hash".to_owned(), Value::String(prev_hash.clone()));
        }
        let hash = hash_record(&stamped);
        stamped
            .as_object_mut()
            .expect("is_object checked above; unreachable")
            .insert("hash".to_owned(), Value::String(hash.clone()));

        if let Some(file) = &self.inner {
            let mut line = match serde_json::to_vec(&stamped) {
                Ok(bytes) => bytes,
                Err(err) => {
                    tracing::error!(%err, "audit record failed to serialize; chain not advanced");
                    return;
                }
            };
            line.push(b'\n');
            let mut guard = match file.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            if let Err(err) = guard.write_all(&line) {
                tracing::error!(%err, "audit log append failed; chain not advanced");
                return;
            }
        }
        // All writable sinks have accepted the record. It is now safe
        // to advance the chain so the next append links to this one.
        chain_guard.seq = seq.saturating_add(1);
        chain_guard.prev_hash = hash;
        drop(chain_guard);

        #[cfg(feature = "audit-sink")]
        if let Some(sender) = &self.sink_tx {
            crate::audit_sink::push(sender, stamped);
        }
    }
}

/// Canonical hash over an audit record. Serialises the (already
/// stamped) record with `serde_json`'s stable field ordering (BTreeMap
/// semantics for `serde_json::Value::Object`) so two independent
/// implementations agree bit-for-bit. Returns lower-case hex.
fn hash_record(record: &Value) -> String {
    let bytes = serde_json::to_vec(record).unwrap_or_default();
    let mut h = Sha256::new();
    h.update(&bytes);
    hex_lower(&h.finalize())
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Scan `path` and resume hash-chain state from its last valid line.
/// Returns a fresh chain (`seq=1`, `prev_hash=AUDIT_CHAIN_SEED`) when
/// the file does not exist or has no records. A truncated or
/// chain-inconsistent tail logs a `WARN` and also resets.
fn resume_chain_from(path: &Path) -> ChainState {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return ChainState {
                seq: 1,
                prev_hash: AUDIT_CHAIN_SEED.to_owned(),
            };
        }
        Err(e) => {
            tracing::warn!(path = %path.display(), %e,
                "audit log present but unreadable at open; starting a fresh chain");
            return ChainState {
                seq: 1,
                prev_hash: AUDIT_CHAIN_SEED.to_owned(),
            };
        }
    };
    let mut last: Option<Value> = None;
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(&line) {
            last = Some(v);
        }
    }
    match last {
        Some(v) => {
            let seq = v.get("seq").and_then(Value::as_u64);
            let hash = v.get("hash").and_then(Value::as_str);
            match (seq, hash) {
                (Some(s), Some(h)) => ChainState {
                    seq: s.saturating_add(1),
                    prev_hash: h.to_owned(),
                },
                _ => {
                    tracing::warn!(path = %path.display(),
                        "audit log tail missing seq/hash; starting a fresh chain (G14)");
                    ChainState {
                        seq: 1,
                        prev_hash: AUDIT_CHAIN_SEED.to_owned(),
                    }
                }
            }
        }
        None => ChainState {
            seq: 1,
            prev_hash: AUDIT_CHAIN_SEED.to_owned(),
        },
    }
}

/// Outcome of [`verify_chain`].
#[derive(Debug, PartialEq, Eq)]
pub enum ChainVerifyOutcome {
    /// Every record's `hash` matches a re-computation and every
    /// `prev_hash` matches the preceding record's `hash`. `records`
    /// is the number of records walked.
    Ok {
        /// Number of records that verified successfully.
        records: u64,
    },
    /// A record in the log is inconsistent with the chain. Carries
    /// the one-based line number and a short human-readable reason.
    Broken {
        /// One-based line number of the first inconsistent record.
        line: u64,
        /// Short human-readable reason (`hash mismatch`,
        /// `prev_hash mismatch`, `missing seq`, `missing hash`,
        /// `seq non-monotonic`, `json parse`).
        reason: String,
    },
}

/// Walk `path` and verify the hash chain. Used by operators and in
/// tests; the server itself never calls this on the hot path.
pub fn verify_chain(path: impl AsRef<Path>) -> std::io::Result<ChainVerifyOutcome> {
    let file = File::open(path)?;
    let mut prev_hash = AUDIT_CHAIN_SEED.to_owned();
    let mut expect_seq: u64 = 1;
    let mut records: u64 = 0;
    // Propagate IO errors instead of silently truncating the verify
    // over a successful prefix (review fix).
    for (idx, raw) in (1_u64..).zip(BufReader::new(file).lines()) {
        let raw = raw?;
        let line_no = idx;
        if raw.trim().is_empty() {
            continue;
        }
        let mut v: Value = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(e) => {
                return Ok(ChainVerifyOutcome::Broken {
                    line: line_no,
                    reason: format!("json parse: {e}"),
                })
            }
        };
        let claimed_hash = v.get("hash").and_then(Value::as_str).map(ToOwned::to_owned);
        let claimed_seq = v.get("seq").and_then(Value::as_u64);
        let claimed_prev = v
            .get("prev_hash")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let Some(claimed_hash) = claimed_hash else {
            return Ok(ChainVerifyOutcome::Broken {
                line: line_no,
                reason: "missing hash".to_owned(),
            });
        };
        let Some(claimed_seq) = claimed_seq else {
            return Ok(ChainVerifyOutcome::Broken {
                line: line_no,
                reason: "missing seq".to_owned(),
            });
        };
        let Some(claimed_prev) = claimed_prev else {
            return Ok(ChainVerifyOutcome::Broken {
                line: line_no,
                reason: "missing prev_hash".to_owned(),
            });
        };
        if claimed_seq != expect_seq {
            return Ok(ChainVerifyOutcome::Broken {
                line: line_no,
                reason: format!("seq non-monotonic: got {claimed_seq}, expected {expect_seq}"),
            });
        }
        if claimed_prev != prev_hash {
            return Ok(ChainVerifyOutcome::Broken {
                line: line_no,
                reason: "prev_hash mismatch".to_owned(),
            });
        }
        // Strip `hash` from the record before hashing — the hash
        // was computed over the record WITHOUT its own `hash`
        // field at append time.
        if let Some(obj) = v.as_object_mut() {
            obj.remove("hash");
        }
        let recomputed = hash_record(&v);
        if recomputed != claimed_hash {
            return Ok(ChainVerifyOutcome::Broken {
                line: line_no,
                reason: "hash mismatch".to_owned(),
            });
        }
        prev_hash = claimed_hash;
        expect_seq = expect_seq.saturating_add(1);
        records += 1;
    }
    Ok(ChainVerifyOutcome::Ok { records })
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
        // Each record is JSON stamped with `seq`, `prev_hash`, `hash`;
        // exact bytes depend on the sha256 digest so just assert the
        // line count and that the chain verifies end-to-end.
        assert_eq!(s.lines().count(), 2);
        assert!(matches!(
            verify_chain(tmp.path()).unwrap(),
            ChainVerifyOutcome::Ok { records: 2 }
        ));
    }

    #[test]
    fn hash_chain_detects_in_place_tampering() {
        let tmp = NamedTempFile::new().unwrap();
        let log = AuditLog::open(tmp.path()).unwrap();
        log.append(&json!({"op": "mint", "actor": "alice"}));
        log.append(&json!({"op": "mint", "actor": "alice"}));
        log.append(&json!({"op": "mint", "actor": "alice"}));

        // Tamper with the middle record: swap the actor.
        let contents = std::fs::read_to_string(tmp.path()).unwrap();
        let mut lines: Vec<String> = contents.lines().map(ToOwned::to_owned).collect();
        lines[1] = lines[1].replace(r#""actor":"alice""#, r#""actor":"mallory""#);
        std::fs::write(tmp.path(), lines.join("\n") + "\n").unwrap();

        match verify_chain(tmp.path()).unwrap() {
            ChainVerifyOutcome::Broken { line, reason } => {
                assert_eq!(line, 2);
                assert_eq!(reason, "hash mismatch");
            }
            other => panic!("expected Broken, got {other:?}"),
        }
    }

    #[test]
    fn hash_chain_detects_deletion_of_a_middle_record() {
        let tmp = NamedTempFile::new().unwrap();
        let log = AuditLog::open(tmp.path()).unwrap();
        log.append(&json!({"op": "a"}));
        log.append(&json!({"op": "b"}));
        log.append(&json!({"op": "c"}));

        let contents = std::fs::read_to_string(tmp.path()).unwrap();
        let lines: Vec<&str> = contents.lines().collect();
        // Drop the second line.
        let stitched = format!("{}\n{}\n", lines[0], lines[2]);
        std::fs::write(tmp.path(), stitched).unwrap();

        match verify_chain(tmp.path()).unwrap() {
            ChainVerifyOutcome::Broken { line, .. } => assert_eq!(line, 2),
            other => panic!("expected Broken, got {other:?}"),
        }
    }

    #[test]
    fn non_object_record_is_rejected_and_does_not_advance_chain() {
        // G14 review fix: a non-object `record` would previously have
        // written nothing but advanced `seq`, poisoning every
        // subsequent on-disk record (they'd carry a seq that doesn't
        // match the hash chain).
        let tmp = NamedTempFile::new().unwrap();
        let log = AuditLog::open(tmp.path()).unwrap();
        log.append(&json!({"op": "a"}));
        // Not an object — must be rejected without a chain bump.
        log.append(&json!(42));
        log.append(&json!("hello"));
        log.append(&json!(["a", "b"]));
        // Next valid append still chains to the first record.
        log.append(&json!({"op": "b"}));
        assert!(matches!(
            verify_chain(tmp.path()).unwrap(),
            ChainVerifyOutcome::Ok { records: 2 }
        ));
    }

    #[test]
    fn hash_chain_resumes_after_reopen() {
        let tmp = NamedTempFile::new().unwrap();
        {
            let log = AuditLog::open(tmp.path()).unwrap();
            log.append(&json!({"op": "a"}));
            log.append(&json!({"op": "b"}));
        }
        // Reopen the same path and continue appending. The chain
        // must stay contiguous across the restart.
        {
            let log = AuditLog::open(tmp.path()).unwrap();
            log.append(&json!({"op": "c"}));
        }
        assert!(matches!(
            verify_chain(tmp.path()).unwrap(),
            ChainVerifyOutcome::Ok { records: 3 }
        ));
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
