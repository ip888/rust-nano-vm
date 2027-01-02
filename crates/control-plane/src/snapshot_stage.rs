//! A private, exclusively created download directory for import and recovery.
use snapshot::{SnapshotStore, StoreError};
use std::os::unix::fs::PermissionsExt;
use tempfile::{Builder, TempDir};

pub(crate) fn download(store: &dyn SnapshotStore, id: u64) -> Result<TempDir, StoreError> {
    let stage = create(id)?;
    store.get(id, stage.path())?;
    Ok(stage)
}

fn create(id: u64) -> std::io::Result<TempDir> {
    Builder::new()
        .prefix(&format!(
            "nanovm-snapshot-import-{}-{id}-",
            std::process::id()
        ))
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
}

#[cfg(test)]
mod tests {
    use super::*;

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
