use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Extension, Router,
};
use control_plane::{router, ApiTokens, AppState, ForkQuota, RecoveryStore};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use snapshot::{SnapshotStore, StoreError};
use tempfile::TempDir;
use tower::ServiceExt;
use vm_core::Hypervisor;
use vm_mock::MockHypervisor;

async fn send(app: Router, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(uri);
    let body = if let Some(body) = body {
        request = request.header("content-type", "application/json");
        Body::from(serde_json::to_vec(&body).unwrap())
    } else {
        Body::empty()
    };
    let response = app.oneshot(request.body(body).unwrap()).await.unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    };
    (status, value)
}

fn app(state: AppState) -> Router {
    router()
        .layer(Extension(Arc::new(ApiTokens::default())))
        .with_state(state)
}

async fn create_vm(app: Router) -> (u64, Value) {
    let (status, body) = send(
        app,
        Method::POST,
        "/v1/vms",
        Some(json!({"memory_mib": 128})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {body}");
    (body["id"].as_u64().unwrap(), body)
}

#[tokio::test]
async fn repeated_create_snapshot_restore_delete_soak_is_stable() {
    let hypervisor = Arc::new(MockHypervisor::new());
    let state: Arc<dyn Hypervisor> = hypervisor.clone();
    let api = app(AppState::with_fork_quota(
        state,
        Arc::new(ForkQuota::new(0.0, 1)),
    ));

    for iteration in 0..50 {
        let (vm_id, _) = create_vm(api.clone()).await;
        let (status, body) = send(
            api.clone(),
            Method::POST,
            &format!("/v1/vms/{vm_id}/start"),
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::NO_CONTENT,
            "iteration {iteration}: {body}"
        );

        let (status, snapshot) = send(
            api.clone(),
            Method::POST,
            &format!("/v1/vms/{vm_id}/snapshot"),
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CREATED,
            "iteration {iteration}: {snapshot}"
        );
        let snapshot_id = snapshot["id"].as_u64().unwrap();

        let (status, fork) = send(
            api.clone(),
            Method::POST,
            &format!("/v1/snapshots/{snapshot_id}/fork"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "iteration {iteration}: {fork}");
        let fork_id = fork["vm"]["id"].as_u64().unwrap();

        for id in [fork_id, vm_id] {
            let (status, body) =
                send(api.clone(), Method::DELETE, &format!("/v1/vms/{id}"), None).await;
            assert_eq!(
                status,
                StatusCode::NO_CONTENT,
                "iteration {iteration}: {body}"
            );
        }
        let (status, body) = send(
            api.clone(),
            Method::DELETE,
            &format!("/v1/snapshots/{snapshot_id}"),
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::NO_CONTENT,
            "iteration {iteration}: {body}"
        );
    }

    assert_eq!(hypervisor.vm_count(), 0);
    assert_eq!(hypervisor.snapshot_count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_creates_restores_and_deletes_leave_consistent_state() {
    let hypervisor = Arc::new(MockHypervisor::new());
    let state: Arc<dyn Hypervisor> = hypervisor.clone();
    let api = app(AppState::new(state));

    let creates =
        futures_util::future::join_all((0..24).map(|_| tokio::spawn(create_vm(api.clone())))).await;
    let mut vm_ids = Vec::new();
    for result in creates {
        vm_ids.push(result.unwrap().0);
    }
    assert_eq!(
        vm_ids
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        24
    );

    let source = vm_ids[0];
    let (status, snapshot) = send(
        api.clone(),
        Method::POST,
        &format!("/v1/vms/{source}/snapshot"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let snapshot_id = snapshot["id"].as_u64().unwrap();

    let restores = futures_util::future::join_all((0..32).map(|_| {
        let api = api.clone();
        tokio::spawn(async move {
            send(
                api,
                Method::POST,
                &format!("/v1/snapshots/{snapshot_id}/restore"),
                None,
            )
            .await
        })
    }))
    .await;
    for result in restores {
        let (status, body) = result.unwrap();
        assert_eq!(status, StatusCode::CREATED, "restore: {body}");
        vm_ids.push(body["id"].as_u64().unwrap());
    }

    let deletes = futures_util::future::join_all(vm_ids.into_iter().map(|id| {
        let api = api.clone();
        tokio::spawn(async move { send(api, Method::DELETE, &format!("/v1/vms/{id}"), None).await })
    }))
    .await;
    for result in deletes {
        let (status, body) = result.unwrap();
        assert_eq!(status, StatusCode::NO_CONTENT, "delete: {body}");
    }

    let delete_path = format!("/v1/snapshots/{snapshot_id}");
    let restore_path = format!("/v1/snapshots/{snapshot_id}/restore");
    let start = Arc::new(tokio::sync::Barrier::new(3));
    let delete_task = {
        let api = api.clone();
        let delete_path = delete_path.clone();
        let start = start.clone();
        tokio::spawn(async move {
            start.wait().await;
            send(api, Method::DELETE, &delete_path, None).await
        })
    };
    let restore_task = {
        let start = start.clone();
        tokio::spawn(async move {
            start.wait().await;
            send(api, Method::POST, &restore_path, None).await
        })
    };
    start.wait().await;
    let (delete_result, restore_result) = tokio::join!(delete_task, restore_task);
    let (delete_status, delete_body) = delete_result.unwrap();
    let (restore_status, restore_body) = restore_result.unwrap();
    assert_eq!(
        delete_status,
        StatusCode::NO_CONTENT,
        "delete: {delete_body}"
    );
    assert!(
        matches!(
            restore_status,
            StatusCode::CREATED | StatusCode::NOT_FOUND | StatusCode::FORBIDDEN
        ),
        "restore raced with delete: {restore_status} {restore_body}"
    );
    assert_eq!(
        hypervisor.vm_count(),
        usize::from(restore_status == StatusCode::CREATED)
    );
    assert_eq!(hypervisor.snapshot_count(), 0);
}

#[tokio::test]
async fn repeated_control_plane_restarts_recover_without_resurrecting_deleted_resources() {
    let temp = TempDir::new().unwrap();
    let state_path = temp.path().join("state.json");
    let store_path = temp.path().join("durable");
    let store: Arc<dyn SnapshotStore> = Arc::new(snapshot::FsSnapshotStore::new(&store_path));

    for generation in 0..8 {
        let hypervisor: Arc<dyn Hypervisor> = Arc::new(MockHypervisor::new());
        let recovery = Arc::new(RecoveryStore::open(&state_path).unwrap());
        let state = AppState::new(hypervisor)
            .with_snapshot_store(Some(store.clone()))
            .with_recovery_store(recovery);
        let report = state.reconcile_restart().unwrap();
        assert_eq!(
            report.unrecoverable(),
            0,
            "generation {generation}: {report:?}"
        );
        let api = app(state);

        let (vm_id, _) = create_vm(api.clone()).await;
        let (status, snapshot) = send(
            api.clone(),
            Method::POST,
            &format!("/v1/vms/{vm_id}/snapshot"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let snapshot_id = snapshot["id"].as_u64().unwrap();
        let (status, body) = send(
            api.clone(),
            Method::POST,
            &format!("/v1/snapshots/{snapshot_id}/export"),
            Some(json!({"as_snapshot_id": 50_000 + generation})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "generation {generation}: {body}");
        let (status, body) = send(
            api,
            Method::POST,
            &format!("/v1/snapshots/{snapshot_id}/restore"),
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CREATED,
            "generation {generation}: {body}"
        );
    }

    let final_state = AppState::new(Arc::new(MockHypervisor::new()))
        .with_snapshot_store(Some(store))
        .with_recovery_store(Arc::new(RecoveryStore::open(&state_path).unwrap()));
    let report = final_state.reconcile_restart().unwrap();
    assert_eq!(report.unrecoverable(), 0, "final report: {report:?}");
    assert_eq!(report.recreated(), 24);
}

#[tokio::test]
async fn recovery_journal_write_failure_rolls_back_created_vm() {
    let temp = TempDir::new().unwrap();
    let state_path = temp.path().join("state.json");
    let recovery = RecoveryStore::open(&state_path).unwrap();
    std::fs::create_dir(&state_path).unwrap();
    let hypervisor = Arc::new(MockHypervisor::new());
    let state: Arc<dyn Hypervisor> = hypervisor.clone();
    let api = app(AppState::new(state).with_recovery_store(Arc::new(recovery)));

    let (status, body) = send(
        api,
        Method::POST,
        "/v1/vms",
        Some(json!({"memory_mib": 128})),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "body: {body}");
    assert_eq!(hypervisor.vm_count(), 0, "failed persistence orphaned a VM");
}

#[tokio::test]
async fn snapshot_disk_write_failure_rolls_back_capture() {
    let temp = TempDir::new().unwrap();
    let blocker = temp.path().join("not-a-directory");
    std::fs::write(&blocker, b"disk-full stand-in").unwrap();
    let hypervisor = Arc::new(MockHypervisor::new());
    let state: Arc<dyn Hypervisor> = hypervisor.clone();
    let api = app(AppState::new(state));
    let (vm_id, _) = create_vm(api.clone()).await;

    let (status, body) = send(
        api,
        Method::POST,
        &format!("/v1/vms/{vm_id}/snapshot"),
        Some(json!({"to_dir": blocker.join("snapshot")})),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "body: {body}");
    assert_eq!(
        hypervisor.snapshot_count(),
        0,
        "failed snapshot persistence orphaned captured state"
    );
}

#[derive(Debug)]
struct InterruptedStore {
    target: Option<PathBuf>,
}

impl SnapshotStore for InterruptedStore {
    fn put(&self, _: u64, _: &Path) -> Result<(), StoreError> {
        unreachable!("test only exercises import")
    }

    fn get(&self, _: u64, dst_dir: &Path) -> Result<(), StoreError> {
        std::fs::create_dir_all(dst_dir)?;
        std::fs::write(dst_dir.join("manifest.json"), b"{partial")?;
        if let Some(target) = &self.target {
            std::fs::write(target, b"get-failed")?;
        }
        Err(StoreError::Io(std::io::Error::other(
            "injected interrupted download",
        )))
    }

    fn list(&self) -> Result<Vec<u64>, StoreError> {
        Ok(Vec::new())
    }

    fn delete(&self, _: u64) -> Result<(), StoreError> {
        Ok(())
    }

    fn display(&self) -> String {
        "test://interrupted".into()
    }

    fn size_bytes(&self, snap_id: u64) -> Result<u64, StoreError> {
        Err(StoreError::NotFound(snap_id))
    }
}

#[tokio::test]
async fn interrupted_snapshot_import_removes_download_stage() {
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("store-entered");
    let store: Arc<dyn SnapshotStore> = Arc::new(InterruptedStore {
        target: Some(marker.clone()),
    });
    let api = app(AppState::new(Arc::new(MockHypervisor::new())).with_snapshot_store(Some(store)));

    let snapshot_id = 71_u64;
    let (status, body) = send(
        api,
        Method::POST,
        "/v1/snapshots/import",
        Some(json!({"snapshot_id": snapshot_id})),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "body: {body}");
    assert!(marker.exists());

    let prefix = format!(
        "nanovm-snapshot-import-{}-{snapshot_id}-",
        std::process::id()
    );
    let leftovers: Vec<_> = std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
        .collect();
    assert!(
        leftovers.is_empty(),
        "interrupted import stages: {leftovers:?}"
    );
}
