//! A private, exclusively created download directory for import and recovery.
use crate::{error::ApiError, routes::AppState};
use snapshot::{SnapshotStore, StoreError};
use std::os::unix::fs::PermissionsExt;
use tempfile::Builder;
use vm_core::SnapshotId;

pub(crate) struct Stage(std::path::PathBuf);

impl Stage {
    pub(crate) fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(path = %self.0.display(), %error, "snapshot stage cleanup failed");
            }
        }
    }
}

// Keep adoption, ownership and rollback together. Once the blocking task
// starts, dropping the HTTP future cannot interrupt this sequence.
pub(crate) fn adopt(
    state: AppState,
    stage: Stage,
    register: impl FnOnce(&AppState, SnapshotId) -> Result<(), ApiError> + Send + 'static,
) -> tokio::task::JoinHandle<Result<SnapshotId, ApiError>> {
    tokio::task::spawn_blocking(move || {
        let id = state.hypervisor().snapshot_adopt(stage.path())?;
        if let Err(error) = register(&state, id) {
            if let Err(rollback) = state.hypervisor().delete_snapshot(id) {
                let message =
                    format!("snapshot registration failed: {error:?}, rollback failed: {rollback}");
                tracing::error!(snapshot = id.0, %message);
                return Err(ApiError::InternalDyn(message));
            }
            state.ownership().forget_snapshot(id);
            return Err(error);
        }
        Ok(id)
    })
}

pub(crate) fn download(store: &dyn SnapshotStore, id: u64) -> Result<Stage, StoreError> {
    let stage = create(id)?;
    store.get(id, stage.path())?;
    Ok(stage)
}

fn create(id: u64) -> std::io::Result<Stage> {
    let dir = Builder::new()
        .prefix(&format!(
            "nanovm-snapshot-import-{}-{id}-",
            std::process::id()
        ))
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()?;
    Ok(Stage(dir.keep()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (AppState, Stage) {
        let stage = create(94).unwrap();
        snapshot::Manifest::new(94, 4096, 4096, 1)
            .write_to_dir(stage.path())
            .unwrap();
        let state = AppState::new(std::sync::Arc::new(vm_mock::MockHypervisor::new()));
        (state, stage)
    }

    #[tokio::test]
    async fn registration_failure_rolls_back_adoption_and_stage() {
        let (state, stage) = fixture();
        let path = stage.path().to_owned();
        let result = adopt(state.clone(), stage, |_, _| {
            Err(ApiError::InternalDyn("ownership write failed".into()))
        })
        .await
        .unwrap();
        assert!(
            matches!(result, Err(ApiError::InternalDyn(msg)) if msg == "ownership write failed")
        );
        assert!(state.hypervisor().list_snapshots().unwrap().is_empty());
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn cancelled_request_does_not_interrupt_registration() {
        use std::time::Duration;
        let (state, stage) = fixture();
        let path = stage.path().to_owned();
        let (entered, waiting) = tokio::sync::oneshot::channel();
        let (resume, paused) = std::sync::mpsc::channel();
        let task = adopt(state.clone(), stage, move |state, id| {
            entered.send(id).unwrap();
            paused.recv_timeout(Duration::from_secs(5)).unwrap();
            state
                .ownership()
                .try_record_snapshot(id, &crate::auth::OrgId::new("tenant"))
                .map_err(|error| ApiError::InternalDyn(error.to_string()))
        });
        let id = waiting.await.unwrap();
        drop(task);
        assert!(path.exists());
        resume.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while path.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(state.ownership().snapshot_owner(id).as_str(), "tenant");
        state.hypervisor().delete_snapshot(id).unwrap();
    }

    #[test]
    fn simultaneous_stages_are_private_and_clean_up_independently() {
        let first = create(93).unwrap();
        let second = create(93).unwrap();
        let path = first.path().to_path_buf();
        assert_ne!(path, second.path());
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        std::fs::write(path.join("partial"), b"partial").unwrap();
        let marker = second.path().join("keep");
        std::fs::write(&marker, b"unrelated").unwrap();
        drop(first);
        assert!(!path.exists());
        assert_eq!(std::fs::read(marker).unwrap(), b"unrelated");
    }
}
