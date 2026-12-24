//! `DELETE /v1/orgs/me/data` — per-org hard-delete of all VMs and snapshots.
//!
//! The endpoint purges every VM and snapshot the caller's org owns:
//!
//! 1. Enumerate the org's VMs via [`crate::ownership::Ownership::vms_owned_by`]
//!    and destroy each one, mirroring the recovery-journal flow of
//!    `DELETE /v1/vms/:id` (`begin_vm_delete` → `destroy` → `mark_done`
//!    → `try_forget_vm` → `finalize`). A node with a recovery journal
//!    configured stays consistent with the one-item handler.
//! 2. Enumerate the org's snapshots and delete each one, mirroring the
//!    recovery-journal flow of `DELETE /v1/snapshots/:id`. Warm-pool
//!    children are drained before each delete.
//! 3. Repeat enumeration up to [`PURGE_MAX_PASSES`] times so a concurrent
//!    `create_vm` / `fork` that lands a new row mid-sweep is caught on
//!    the next pass instead of leaving a 200-OK with orphan resources.
//!
//! The middleware at [`crate::audit`] appends one audit line for this
//! `DELETE /v1/orgs/me/data` call automatically (same as every other
//! mutating `/v1/*` call), so the operator's JSONL trail records the
//! purge without the handler emitting anything itself.
//!
//! The purge is **best-effort** within a pass: a failure on an
//! individual VM or snapshot is recorded as a `skipped` entry and
//! does **not** abort the rest of the sweep. Backend error strings
//! are not surfaced to the caller (they can carry host-side detail);
//! each skipped entry carries a stable code (`backend` / `ownership`)
//! and the operator reads the full error from the control-plane log.
//!
//! Role: `Admin` only — the endpoint is reserved for account-closure
//! workflows. The `Developer` role can delete items one by one via
//! `DELETE /v1/vms/:id` / `DELETE /v1/snapshots/:id`.
//!
//! The endpoint purges only the **caller's** org; there is no path
//! parameter that would let one org reach into another.

use axum::{
    extract::{Extension, State},
    Json,
};
use serde::{Deserialize, Serialize};

use crate::auth::{require_role, OrgId, Role};
use crate::error::ApiError;
use crate::routes::AppState;

use vm_core::{SnapshotId, VmId};

/// Maximum number of enumerate-and-sweep passes before the handler
/// returns. A concurrent `create_vm` / `fork` on the same org that
/// lands mid-sweep is caught on the next pass. In practice one pass
/// is enough; the extra passes are a cheap safety belt.
const PURGE_MAX_PASSES: usize = 3;

/// Reason an individual delete failed. Stable, machine-readable;
/// does not carry host-side detail — the operator reads the full
/// error from the control-plane log.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PurgeSkipReason {
    /// The hypervisor backend refused the delete.
    Backend,
    /// The ownership store failed to update.
    Ownership,
    /// The recovery journal failed to update.
    Recovery,
}

/// One item the sweep could not finish on.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub struct PurgeSkip {
    /// `"vm"` or `"snapshot"`.
    pub kind: PurgeKind,
    /// Numeric id of the item.
    pub id: u64,
    /// Machine-readable reason.
    pub reason: PurgeSkipReason,
}

/// Which kind of resource a [`PurgeSkip`] refers to.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PurgeKind {
    Vm,
    Snapshot,
}

/// JSON response body of [`purge_my_org`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OrgPurgeResponse {
    /// Caller's org id.
    pub org: String,
    /// VMs that were successfully destroyed in this call.
    pub vms_deleted: usize,
    /// Snapshots that were successfully deleted in this call.
    pub snapshots_deleted: usize,
    /// Items the sweep could not finish on. The caller can retry the
    /// endpoint to mop these up once the underlying failure clears.
    pub skipped: Vec<PurgeSkip>,
}

/// `DELETE /v1/orgs/me/data` handler.
pub(crate) async fn purge_my_org(
    State(state): State<AppState>,
    Extension(org): Extension<OrgId>,
    Extension(role): Extension<Role>,
) -> Result<Json<OrgPurgeResponse>, ApiError> {
    require_role(role, Role::Admin)?;

    let mut vms_deleted = 0usize;
    let mut snapshots_deleted = 0usize;
    let mut skipped: Vec<PurgeSkip> = Vec::new();

    for _ in 0..PURGE_MAX_PASSES {
        let vms: Vec<VmId> = state.ownership().vms_owned_by(&org).into_iter().collect();
        let snaps: Vec<SnapshotId> = state
            .ownership()
            .snapshots_owned_by(&org)
            .into_iter()
            .collect();
        if vms.is_empty() && snaps.is_empty() {
            break;
        }

        for vm_id in vms {
            match purge_one_vm(&state, vm_id, &org).await {
                PurgeOutcome::Deleted => vms_deleted += 1,
                PurgeOutcome::AlreadyGone => {}
                PurgeOutcome::Skipped(reason) => skipped.push(PurgeSkip {
                    kind: PurgeKind::Vm,
                    id: vm_id.0,
                    reason,
                }),
            }
        }
        for snap_id in snaps {
            match purge_one_snapshot(&state, snap_id, &org).await {
                PurgeOutcome::Deleted => snapshots_deleted += 1,
                PurgeOutcome::AlreadyGone => {}
                PurgeOutcome::Skipped(reason) => skipped.push(PurgeSkip {
                    kind: PurgeKind::Snapshot,
                    id: snap_id.0,
                    reason,
                }),
            }
        }
    }

    tracing::info!(
        org = %org,
        vms_deleted,
        snapshots_deleted,
        skipped = skipped.len(),
        "per-org hard-delete complete"
    );

    Ok(Json(OrgPurgeResponse {
        org: org.as_str().to_string(),
        vms_deleted,
        snapshots_deleted,
        skipped,
    }))
}

enum PurgeOutcome {
    Deleted,
    AlreadyGone,
    Skipped(PurgeSkipReason),
}

async fn purge_one_vm(state: &AppState, vm_id: VmId, org: &OrgId) -> PurgeOutcome {
    let lifecycle = state.lifecycle_operation(vm_id);
    let _guard = lifecycle.lock_owned().await;
    if let Some(recovery) = state.recovery_store() {
        if let Err(error) = recovery.begin_vm_delete(vm_id) {
            tracing::warn!(vm = vm_id.0, %error, "org-purge: begin_vm_delete failed");
            return PurgeOutcome::Skipped(PurgeSkipReason::Recovery);
        }
    }
    state.deactivate_endpoints(vm_id);
    let destroyed = match state.hypervisor().destroy(vm_id) {
        Ok(()) => Some(false),
        Err(vm_core::VmError::UnknownVm(_)) if state.recovery_store().is_some() => Some(true),
        Err(vm_core::VmError::UnknownVm(_)) => Some(true),
        Err(error) => {
            tracing::warn!(vm = vm_id.0, %error, "org-purge: destroy failed");
            state.reactivate_endpoints(vm_id);
            return PurgeOutcome::Skipped(PurgeSkipReason::Backend);
        }
    };
    state.forget_endpoint_state(vm_id);
    if let Some(recovery) = state.recovery_store() {
        if let Err(error) = recovery.mark_vm_delete_done(vm_id) {
            tracing::warn!(vm = vm_id.0, %error, "org-purge: mark_vm_delete_done failed");
            return PurgeOutcome::Skipped(PurgeSkipReason::Recovery);
        }
        if let Err(error) = state.ownership().try_forget_vm(vm_id) {
            tracing::warn!(vm = vm_id.0, %error, "org-purge: try_forget_vm failed");
            return PurgeOutcome::Skipped(PurgeSkipReason::Ownership);
        }
        if let Err(error) = recovery.finalize_vm_delete(vm_id) {
            tracing::warn!(vm = vm_id.0, %error, "org-purge: finalize_vm_delete failed");
            let _ = state.ownership().try_record_vm(vm_id, org);
            return PurgeOutcome::Skipped(PurgeSkipReason::Recovery);
        }
    } else {
        state.ownership().forget_vm(vm_id);
    }
    match destroyed {
        Some(true) => PurgeOutcome::AlreadyGone,
        _ => PurgeOutcome::Deleted,
    }
}

async fn purge_one_snapshot(state: &AppState, snap_id: SnapshotId, org: &OrgId) -> PurgeOutcome {
    let operation = state.snapshot_operation(snap_id);
    let _guard = operation.lock_owned().await;
    if let Some(recovery) = state.recovery_store() {
        if let Err(error) = recovery.begin_snapshot_delete(snap_id) {
            tracing::warn!(snapshot = snap_id.0, %error, "org-purge: begin_snapshot_delete failed");
            return PurgeOutcome::Skipped(PurgeSkipReason::Recovery);
        }
    }
    state.warm_pool().drain(snap_id);
    let deleted = match state.hypervisor().delete_snapshot(snap_id) {
        Ok(()) => Some(false),
        Err(vm_core::VmError::UnknownSnapshot(_)) => Some(true),
        Err(error) => {
            tracing::warn!(snapshot = snap_id.0, %error, "org-purge: delete_snapshot failed");
            return PurgeOutcome::Skipped(PurgeSkipReason::Backend);
        }
    };
    if let Some(recovery) = state.recovery_store() {
        if let Err(error) = recovery.mark_snapshot_delete_done(snap_id) {
            tracing::warn!(snapshot = snap_id.0, %error, "org-purge: mark_snapshot_delete_done failed");
            return PurgeOutcome::Skipped(PurgeSkipReason::Recovery);
        }
        if let Err(error) = state.ownership().try_forget_snapshot(snap_id) {
            tracing::warn!(snapshot = snap_id.0, %error, "org-purge: try_forget_snapshot failed");
            return PurgeOutcome::Skipped(PurgeSkipReason::Ownership);
        }
        if let Err(error) = recovery.finalize_snapshot_delete(snap_id) {
            tracing::warn!(snapshot = snap_id.0, %error, "org-purge: finalize_snapshot_delete failed");
            let _ = state.ownership().try_record_snapshot(snap_id, org);
            return PurgeOutcome::Skipped(PurgeSkipReason::Recovery);
        }
    } else {
        state.ownership().forget_snapshot(snap_id);
    }
    state.forget_snapshot_operation(snap_id);
    match deleted {
        Some(true) => PurgeOutcome::AlreadyGone,
        _ => PurgeOutcome::Deleted,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::ApiTokens;
    use crate::routes::router;
    use crate::AppState;
    use axum::body::{to_bytes, Body};
    use axum::http::{Method, Request, StatusCode};
    use axum::Extension;
    use std::sync::Arc;
    use tower::ServiceExt;
    use vm_core::{Hypervisor, VmConfig};

    async fn send(
        app: axum::Router,
        method: Method,
        uri: &str,
        token: &str,
    ) -> axum::http::Response<Body> {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .expect("build request");
        app.oneshot(req).await.expect("send request")
    }

    #[tokio::test]
    async fn purge_my_org_deletes_vms_and_snapshots_of_caller() {
        let hypervisor = Arc::new(vm_mock::MockHypervisor::new());
        let vm = hypervisor
            .create_vm(&VmConfig::default())
            .expect("create VM");
        let snap = hypervisor.snapshot(vm.id).expect("snapshot");
        let state = AppState::new(hypervisor);
        let org = OrgId::new("acme");
        state.ownership().record_vm(vm.id, org.clone());
        state.ownership().record_snapshot(snap, org.clone());

        let tokens = Arc::new(ApiTokens::from_csv("acme:admin-token@admin"));
        let app = router().layer(Extension(tokens)).with_state(state.clone());

        let resp = send(app, Method::DELETE, "/v1/orgs/me/data", "admin-token").await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = to_bytes(resp.into_body(), 4096).await.expect("read body");
        let parsed: OrgPurgeResponse = serde_json::from_slice(&body).expect("parse");
        assert_eq!(parsed.org, "acme");
        assert_eq!(parsed.vms_deleted, 1);
        assert_eq!(parsed.snapshots_deleted, 1);
        assert!(parsed.skipped.is_empty());

        assert!(state.ownership().vms_owned_by(&org).is_empty());
        assert!(state.ownership().snapshots_owned_by(&org).is_empty());
    }

    #[tokio::test]
    async fn purge_my_org_on_empty_org_returns_zero_counts() {
        let hypervisor = Arc::new(vm_mock::MockHypervisor::new());
        let state = AppState::new(hypervisor);
        let tokens = Arc::new(ApiTokens::from_csv("acme:admin-token@admin"));
        let app = router().layer(Extension(tokens)).with_state(state);

        let resp = send(app, Method::DELETE, "/v1/orgs/me/data", "admin-token").await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = to_bytes(resp.into_body(), 4096).await.expect("read body");
        let parsed: OrgPurgeResponse = serde_json::from_slice(&body).expect("parse");
        assert_eq!(parsed.vms_deleted, 0);
        assert_eq!(parsed.snapshots_deleted, 0);
        assert!(parsed.skipped.is_empty());
    }

    #[tokio::test]
    async fn purge_my_org_requires_admin_rejects_developer() {
        let hypervisor = Arc::new(vm_mock::MockHypervisor::new());
        let state = AppState::new(hypervisor);
        let tokens = Arc::new(ApiTokens::from_csv("acme:dev-token@developer"));
        let app = router().layer(Extension(tokens)).with_state(state);

        let resp = send(app, Method::DELETE, "/v1/orgs/me/data", "dev-token").await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn purge_my_org_requires_admin_rejects_viewer() {
        let hypervisor = Arc::new(vm_mock::MockHypervisor::new());
        let state = AppState::new(hypervisor);
        let tokens = Arc::new(ApiTokens::from_csv("acme:v-token@viewer"));
        let app = router().layer(Extension(tokens)).with_state(state);

        let resp = send(app, Method::DELETE, "/v1/orgs/me/data", "v-token").await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn purge_my_org_does_not_touch_other_org() {
        let hypervisor = Arc::new(vm_mock::MockHypervisor::new());
        let mine = hypervisor
            .create_vm(&VmConfig::default())
            .expect("create mine");
        let other = hypervisor
            .create_vm(&VmConfig::default())
            .expect("create other");
        let state = AppState::new(hypervisor);
        let acme = OrgId::new("acme");
        let widgets = OrgId::new("widgets");
        state.ownership().record_vm(mine.id, acme.clone());
        state.ownership().record_vm(other.id, widgets.clone());

        let tokens = Arc::new(ApiTokens::from_csv("acme:admin-token@admin"));
        let app = router().layer(Extension(tokens)).with_state(state.clone());

        let resp = send(app, Method::DELETE, "/v1/orgs/me/data", "admin-token").await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(state.ownership().vms_owned_by(&acme).is_empty());
        assert_eq!(state.ownership().vms_owned_by(&widgets).len(), 1);
    }

    #[tokio::test]
    async fn skipped_entries_do_not_leak_backend_errors() {
        // The mock hypervisor won't fail destroy; this test just
        // documents that the response schema has no error-detail
        // field by checking the type ser/de contract.
        let skip = PurgeSkip {
            kind: PurgeKind::Vm,
            id: 42,
            reason: PurgeSkipReason::Backend,
        };
        let json = serde_json::to_string(&skip).expect("serialize");
        assert_eq!(json, r#"{"kind":"vm","id":42,"reason":"backend"}"#);
    }
}
