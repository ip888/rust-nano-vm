//! `POST /v1/snapshots/:id/export` and `POST /v1/snapshots/import`.
//!
//! These are the customer-facing endpoints that turn a local
//! snapshot into a durable artifact in S3 / MinIO / etc., and pull
//! one back into a fresh control-plane process. They're the wire
//! face of the "snapshot once → durable → fork anywhere" story.

use axum::{
    extract::{
        rejection::{JsonRejection, PathRejection},
        Extension, Path, State,
    },
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use vm_core::SnapshotId;

use crate::auth::{require_role, OrgId, Role};
use crate::error::ApiError;
use crate::routes::AppState;

struct ImportDirGuard(std::path::PathBuf);

impl Drop for ImportDirGuard {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(
                    path = %self.0.display(),
                    %error,
                    "could not clean interrupted snapshot import"
                );
            }
        }
    }
}

/// Request body for `POST /v1/snapshots/:id/export`. Empty body
/// (`{}`) is fine — the response carries the URI the snapshot
/// ended up at, derived from the configured store.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct ExportRequest {
    /// Optional snapshot id to use as the durable-storage key. When
    /// `None`, the local `:id` is reused. Useful when callers want
    /// a stable, predictable id in the store (e.g. `42` instead of
    /// whatever in-process counter the producer assigned).
    #[serde(default)]
    pub as_snapshot_id: Option<u64>,
}

/// Response body for `POST /v1/snapshots/:id/export`.
#[derive(Debug, Serialize)]
pub(crate) struct ExportResponse {
    /// Display URI of the durable artifact
    /// (`s3://bucket/prefix/snap-42`, `file:///path/snap-42`).
    pub uri: String,
    /// The id under which the snapshot was stored. Pass this back
    /// to the import endpoint to pull it again.
    pub snapshot_id: u64,
}

/// Request body for `POST /v1/snapshots/import`.
#[derive(Debug, Deserialize)]
pub(crate) struct ImportRequest {
    /// Snapshot id to fetch from the durable store. Must have been
    /// previously written (by this control plane or any other; the
    /// on-disk layout is portable).
    pub snapshot_id: u64,
}

/// Response body for `POST /v1/snapshots/import`. The newly-adopted
/// snapshot id is local-process-unique and the customer should use
/// it for subsequent `/restore` or `/fork` calls.
#[derive(Debug, Serialize)]
pub(crate) struct ImportResponse {
    /// Local snapshot id assigned to the adopted snapshot. Use this
    /// in subsequent `/v1/snapshots/:id/restore` or
    /// `/v1/snapshots/:id/fork` calls.
    pub snapshot_id: u64,
    /// Display URI of the source artifact, for log clarity.
    pub source_uri: String,
}

pub(crate) async fn export_snapshot(
    State(state): State<AppState>,
    Extension(org): Extension<OrgId>,
    Extension(role): Extension<Role>,
    id: Result<Path<u64>, PathRejection>,
    body: Result<Json<ExportRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<ExportResponse>), ApiError> {
    // Export writes a tenant's snapshot into operator-controlled durable
    // storage; require Developer+ so a Viewer token cannot exfiltrate.
    require_role(role, Role::Developer)?;
    let Path(id) = id?;
    let snap = SnapshotId(id);
    // Cross-org access check before doing anything expensive.
    state.ownership().require_snapshot_access(snap, &org)?;
    let operation = state.snapshot_operation(snap);
    let _guard = operation.lock_owned().await;
    let Json(req) = body.unwrap_or(Json(ExportRequest::default()));
    let store = state
        .snapshot_store()
        .ok_or_else(|| ApiError::Unsupported {
            code: "storage_unsupported",
            message: "no durable snapshot store configured \
                      (set NANOVM_SNAPSHOT_STORE before starting the control plane)"
                .into(),
        })?
        .clone();

    let hypervisor = state.hypervisor().clone();
    let dir = tokio::task::spawn_blocking(move || hypervisor.snapshot_export_dir(snap))
        .await
        .map_err(|error| ApiError::InternalDyn(format!("export lookup panicked: {error}")))?
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::Unsupported {
            code: "snapshot_export_unsupported",
            message: format!("snapshot id {id} has no on-disk representation on this backend"),
        })?;

    // Move the blocking store call onto the blocking pool so we
    // don't park the reactor for the duration of a multi-MiB
    // upload.
    let target_id = req.as_snapshot_id.unwrap_or(id);
    let store_uri = store.display();
    let display_uri = format!("{store_uri}/snap-{target_id}");
    let store_for_task = store.clone();
    tokio::task::spawn_blocking(move || store_for_task.put(target_id, &dir))
        .await
        .map_err(|e| ApiError::InternalDyn(format!("export task panicked: {e}")))?
        .map_err(|e| store_err_to_api(e, &display_uri))?;
    if let Some(recovery) = state.recovery_store() {
        if let Err(error) = recovery.mark_snapshot_durable(snap, SnapshotId(target_id)) {
            let cleanup_store = store.clone();
            let cleanup = tokio::task::spawn_blocking(move || cleanup_store.delete(target_id))
                .await
                .map_err(|cleanup| {
                    ApiError::InternalDyn(format!(
                        "recovery journal write failed: {error}; durable artifact cleanup task \
                         panicked: {cleanup}"
                    ))
                })?;
            return Err(match cleanup {
                Ok(()) => ApiError::InternalDyn(error.to_string()),
                Err(cleanup) => ApiError::InternalDyn(format!(
                    "recovery journal write failed: {error}; durable artifact cleanup also \
                     failed: {cleanup}"
                )),
            });
        }
    }

    Ok((
        StatusCode::OK,
        Json(ExportResponse {
            uri: display_uri,
            snapshot_id: target_id,
        }),
    ))
}

pub(crate) async fn import_snapshot(
    State(state): State<AppState>,
    Extension(org): Extension<OrgId>,
    Extension(role): Extension<Role>,
    body: Result<Json<ImportRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<ImportResponse>), ApiError> {
    // Developer+ to pull an artifact down and attach it to this org.
    require_role(role, Role::Developer)?;
    let Json(req) = body?;
    // Durable-store keys are a single flat namespace shared by every
    // caller. Without the check below a tenant could enumerate ids
    // and adopt another tenant's exported snapshot — which contains
    // guest RAM and therefore the other tenant's secrets.
    //
    // Policy: when a recovery journal is configured, the caller must
    // match the org that previously exported this durable id. An
    // unseen durable id (no local record) is only importable by an
    // `Admin` — the operator re-populating a fresh control plane
    // from a known-good bucket. Without a recovery journal we fall
    // back to the same `Admin`-only posture because the owner cannot
    // be verified.
    let recovered_owner = state
        .recovery_store()
        .and_then(|rec| rec.durable_snapshot_owner(SnapshotId(req.snapshot_id)));
    match recovered_owner {
        Some(owner) if owner != org => {
            // Mirror the shape of the generic "not found" path so the
            // existence of someone else's snapshot is not leaked.
            return Err(ApiError::NotFound {
                code: "snapshot_not_in_store",
                message: format!("snapshot id {} not found", req.snapshot_id),
            });
        }
        Some(_) => { /* caller owns this durable id */ }
        None => {
            require_role(role, Role::Admin).map_err(|_| ApiError::NotFound {
                code: "snapshot_not_in_store",
                message: format!("snapshot id {} not found", req.snapshot_id),
            })?;
        }
    }
    let store = state
        .snapshot_store()
        .ok_or_else(|| ApiError::Unsupported {
            code: "storage_unsupported",
            message: "no durable snapshot store configured \
                      (set NANOVM_SNAPSHOT_STORE before starting the control plane)"
                .into(),
        })?
        .clone();

    let store_uri = store.display();
    let display_uri = format!("{store_uri}/snap-{}", req.snapshot_id);

    // Download into a per-request temp directory. We never reuse the
    // path across calls so concurrent imports of the same store id
    // don't race on the disk layout.
    let pid = std::process::id();
    let nonce = uniq_nonce();
    let target_dir = std::env::temp_dir().join(format!(
        "nanovm-snapshot-import-{}-{}-{}",
        pid, req.snapshot_id, nonce
    ));
    let import_guard = ImportDirGuard(target_dir.clone());
    let store_for_task = store.clone();
    let target_for_task = target_dir.clone();
    let src_snap_id = req.snapshot_id;
    let (download, import_guard) = tokio::task::spawn_blocking(move || {
        let result = store_for_task.get(src_snap_id, &target_for_task);
        (result, import_guard)
    })
    .await
    .map_err(|e| ApiError::InternalDyn(format!("import task panicked: {e}")))?;
    download.map_err(|e| store_err_to_api(e, &display_uri))?;

    let hv = state.hypervisor().clone();
    let target_dir_for_adopt = target_dir.clone();
    let (adopted, import_guard) = tokio::task::spawn_blocking(move || {
        let result = hv.snapshot_adopt(&target_dir_for_adopt);
        (result, import_guard)
    })
    .await
    .map_err(|e| ApiError::InternalDyn(format!("adopt task panicked: {e}")))?;
    let local_id = adopted.map_err(ApiError::from)?;

    // Record ownership so the importing org sees the snapshot in
    // `/v1/snapshots` lists and can `restore` / `fork` / `delete` it.
    // Without this the adopted snapshot lands in the default-org
    // bucket and isn't reachable from a non-operator caller.
    state.ownership().record_snapshot(local_id, org.clone());
    if let Some(recovery) = state.recovery_store() {
        if let Err(error) =
            recovery.record_durable_snapshot(local_id, SnapshotId(src_snap_id), &org)
        {
            return Err(match state.hypervisor().delete_snapshot(local_id) {
                Ok(()) => {
                    state.ownership().forget_snapshot(local_id);
                    ApiError::InternalDyn(error.to_string())
                }
                Err(rollback) => ApiError::InternalDyn(format!(
                    "recovery journal write failed: {error}; imported snapshot cleanup also \
                     failed: {rollback}"
                )),
            });
        }
    }

    drop(import_guard);

    Ok((
        StatusCode::CREATED,
        Json(ImportResponse {
            snapshot_id: local_id.0,
            source_uri: display_uri,
        }),
    ))
}

/// Map a `snapshot::StoreError` into the right `ApiError` so
/// customers see meaningful HTTP status codes rather than generic 5xx.
fn store_err_to_api(err: snapshot::StoreError, uri: &str) -> ApiError {
    use snapshot::StoreError;
    match err {
        StoreError::NotFound(id) => ApiError::NotFound {
            code: "snapshot_not_in_store",
            message: format!("{uri}: snapshot id {id} not found"),
        },
        StoreError::Auth(msg) => ApiError::Unauthorized(format!("snapshot store auth: {msg}")),
        StoreError::BadUri(msg) => ApiError::Bad(format!("snapshot store uri: {msg}")),
        StoreError::Format(e) => ApiError::Bad(format!("snapshot store format: {e}")),
        StoreError::Conflict(id) => ApiError::Conflict {
            code: "snapshot_store_conflict",
            message: format!(
                "snapshot store key {id} is already occupied; choose a new as_snapshot_id"
            ),
        },
        // Network and IO failures bubble up as 5xx — they're
        // operational rather than client-fixable.
        StoreError::Network(msg) => ApiError::InternalDyn(format!("snapshot store network: {msg}")),
        StoreError::Io(e) => ApiError::InternalDyn(format!("snapshot store io: {e}")),
        // `StoreError` is #[non_exhaustive]; fall back to a generic
        // 500 for any future variants. Re-route them explicitly if a
        // better classification matters.
        other => ApiError::InternalDyn(format!("snapshot store: {other}")),
    }
}

/// Cheap process-local id source for the import temp-dir name.
/// Doesn't need to be cryptographically unique — collisions only
/// matter within a single process, and any in-flight import already
/// holds its own temp dir for the duration.
fn uniq_nonce() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::Relaxed)
}
