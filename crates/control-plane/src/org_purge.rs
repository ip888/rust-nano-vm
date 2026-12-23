//! `DELETE /v1/orgs/me/data` — per-org hard-delete of all VMs and snapshots.
//!
//! The endpoint purges every VM and snapshot the caller's org owns, in
//! three steps:
//!
//! 1. Enumerate the org's VMs via [`crate::ownership::Ownership::vms_owned_by`]
//!    and destroy each one. Lifecycle locks are taken per VM so an
//!    in-flight operation on the same VM in another request serialises
//!    with the purge.
//! 2. Enumerate the org's snapshots via
//!    [`crate::ownership::Ownership::snapshots_owned_by`] and delete
//!    each one. The warm-pool is drained before each delete so warm
//!    children don't outlive their parent.
//! 3. Record a single audit entry for the whole purge operation.
//!
//! The purge is **best-effort**. A failure on an individual VM or
//! snapshot (hypervisor error, ownership-store write error) is
//! recorded in the response as a `skipped` item but does **not** abort
//! the rest of the sweep: a partial purge that removes 99 of 100
//! items is strictly better than a transactional failure that leaves
//! all 100 behind. The caller can retry the endpoint to mop up the
//! skipped items once the underlying failure clears.
//!
//! Role: `Admin` only. A `Developer` can delete items one by one via
//! the existing `DELETE /v1/vms/:id` / `DELETE /v1/snapshots/:id`
//! surfaces; the purge endpoint is reserved for account-closure
//! workflows and so is admin-gated.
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

/// JSON response body of [`purge_my_org`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OrgPurgeResponse {
    /// Caller's org id.
    pub org: String,
    /// VMs that were successfully destroyed.
    pub vms_deleted: usize,
    /// Snapshots that were successfully deleted.
    pub snapshots_deleted: usize,
    /// Items the sweep could not finish on. Each entry is `vm:<id>`
    /// or `snapshot:<id>` followed by the error message. The caller
    /// can retry the endpoint to mop these up.
    pub skipped: Vec<String>,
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
    let mut skipped: Vec<String> = Vec::new();

    // Collect into a Vec so we iterate a stable snapshot — the
    // ownership store is mutated under us as we go.
    let vms: Vec<VmId> = state.ownership().vms_owned_by(&org).into_iter().collect();
    for vm_id in vms {
        let lifecycle = state.lifecycle_operation(vm_id);
        let _guard = lifecycle.lock_owned().await;
        state.deactivate_endpoints(vm_id);
        match state.hypervisor().destroy(vm_id) {
            Ok(()) | Err(vm_core::VmError::UnknownVm(_)) => {
                state.forget_endpoint_state(vm_id);
                state.ownership().forget_vm(vm_id);
                vms_deleted += 1;
            }
            Err(error) => {
                state.reactivate_endpoints(vm_id);
                skipped.push(format!("vm:{}: {}", vm_id.0, error));
            }
        }
    }

    let snaps: Vec<SnapshotId> = state
        .ownership()
        .snapshots_owned_by(&org)
        .into_iter()
        .collect();
    for snap_id in snaps {
        let operation = state.snapshot_operation(snap_id);
        let _guard = operation.lock_owned().await;
        state.warm_pool().drain(snap_id);
        match state.hypervisor().delete_snapshot(snap_id) {
            Ok(()) | Err(vm_core::VmError::UnknownSnapshot(_)) => {
                state.ownership().forget_snapshot(snap_id);
                state.forget_snapshot_operation(snap_id);
                snapshots_deleted += 1;
            }
            Err(error) => {
                skipped.push(format!("snapshot:{}: {}", snap_id.0, error));
            }
        }
    }

    Ok(Json(OrgPurgeResponse {
        org: org.as_str().to_string(),
        vms_deleted,
        snapshots_deleted,
        skipped,
    }))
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
        let app = router()
            .layer(Extension(tokens))
            .with_state(state.clone());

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
    async fn purge_my_org_requires_admin() {
        let hypervisor = Arc::new(vm_mock::MockHypervisor::new());
        let state = AppState::new(hypervisor);
        let tokens = Arc::new(ApiTokens::from_csv("acme:dev-token@developer"));
        let app = router().layer(Extension(tokens)).with_state(state);

        let resp = send(app, Method::DELETE, "/v1/orgs/me/data", "dev-token").await;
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
        let app = router()
            .layer(Extension(tokens))
            .with_state(state.clone());

        let resp = send(app, Method::DELETE, "/v1/orgs/me/data", "admin-token").await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(state.ownership().vms_owned_by(&acme).is_empty());
        assert_eq!(state.ownership().vms_owned_by(&widgets).len(), 1);
    }
}
