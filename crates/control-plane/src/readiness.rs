//! Readiness checks for persistent paths.
//!
//! `/healthz` is pure liveness (the process answers). `/readyz` answers
//! "can this instance durably serve traffic": every configured state
//! directory (audit log, token store, ownership DB, recovery journal,
//! snapshot store, fleet socket/snapshot dirs) must still be writable.
//! A detached or read-only PVC therefore removes the pod from the
//! Service instead of failing individual requests.
//!
//! The same check runs once at startup so a misconfigured volume aborts
//! the process rather than serving with silently-lost state.

use std::fmt;
use std::path::{Path, PathBuf};

/// Directories that must be writable for the instance to be ready.
#[derive(Debug, Clone, Default)]
pub struct Readiness {
    dirs: Vec<PathBuf>,
}

/// A directory that failed its writability probe.
#[derive(Debug, Clone)]
pub struct ReadinessFailure {
    /// Directory that failed.
    pub dir: PathBuf,
    /// Human-readable cause.
    pub reason: String,
}

impl fmt::Display for ReadinessFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.dir.display(), self.reason)
    }
}

impl Readiness {
    /// An empty set (always ready).
    pub fn new() -> Self {
        Self::default()
    }

    /// Register the directory that holds `file`. Bare file names map to `.`.
    pub fn require_parent_of(&mut self, file: &Path) {
        let dir = match file.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        self.require_dir(dir);
    }

    /// Register a directory that must be writable.
    pub fn require_dir(&mut self, dir: &Path) {
        if !self.dirs.iter().any(|d| d == dir) {
            self.dirs.push(dir.to_path_buf());
        }
    }

    /// Registered directories.
    pub fn dirs(&self) -> &[PathBuf] {
        &self.dirs
    }

    /// Create every directory (startup only) and probe it.
    pub fn prepare(&self) -> Result<(), Vec<ReadinessFailure>> {
        let mut failures = Vec::new();
        for dir in &self.dirs {
            if let Err(e) = std::fs::create_dir_all(dir) {
                failures.push(ReadinessFailure {
                    dir: dir.clone(),
                    reason: format!("create_dir_all: {e}"),
                });
            }
        }
        match self.check() {
            Ok(()) if failures.is_empty() => Ok(()),
            Ok(()) => Err(failures),
            Err(mut more) => {
                more.retain(|m| !failures.iter().any(|f| f.dir == m.dir));
                failures.extend(more);
                Err(failures)
            }
        }
    }

    /// Probe each directory by creating and removing a scratch file.
    pub fn check(&self) -> Result<(), Vec<ReadinessFailure>> {
        let failures: Vec<_> = self
            .dirs
            .iter()
            .filter_map(|dir| probe_dir(dir).err())
            .collect();
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures)
        }
    }
}

fn probe_dir(dir: &Path) -> Result<(), ReadinessFailure> {
    let fail = |reason: String| ReadinessFailure {
        dir: dir.to_path_buf(),
        reason,
    };
    let meta = std::fs::metadata(dir).map_err(|e| fail(format!("stat: {e}")))?;
    if !meta.is_dir() {
        return Err(fail("not a directory".into()));
    }
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let probe = dir.join(format!(".nanovm-ready-{}-{seq}", std::process::id()));
    std::fs::write(&probe, b"ok").map_err(|e| fail(format!("not writable: {e}")))?;
    std::fs::remove_file(&probe).map_err(|e| fail(format!("probe cleanup: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_checks_do_not_collide() {
        let tmp = tempfile::tempdir().unwrap();
        let mut r = Readiness::new();
        r.require_dir(tmp.path());
        let r = std::sync::Arc::new(r);
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let r = r.clone();
                std::thread::spawn(move || (0..200).all(|_| r.check().is_ok()))
            })
            .collect();
        for h in handles {
            assert!(h.join().unwrap());
        }
    }

    #[test]
    fn empty_is_ready() {
        assert!(Readiness::new().check().is_ok());
    }

    #[test]
    fn writable_dir_is_ready_and_probe_is_cleaned_up() {
        let tmp = tempfile::tempdir().unwrap();
        let mut r = Readiness::new();
        r.require_parent_of(&tmp.path().join("state.json"));
        r.require_dir(tmp.path()); // de-duplicated
        assert_eq!(r.dirs().len(), 1);
        assert!(r.check().is_ok());
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    }

    #[test]
    fn missing_dir_fails_check_but_prepare_creates_it() {
        let tmp = tempfile::tempdir().unwrap();
        let nested = tmp.path().join("a/b");
        let mut r = Readiness::new();
        r.require_dir(&nested);
        let failures = r.check().unwrap_err();
        assert_eq!(failures.len(), 1);
        assert!(failures[0].to_string().contains("stat"));
        assert!(r.prepare().is_ok());
        assert!(r.check().is_ok());
    }

    #[test]
    fn file_in_place_of_dir_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("f");
        std::fs::write(&file, b"x").unwrap();
        let mut r = Readiness::new();
        r.require_dir(&file);
        assert!(r.prepare().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn read_only_dir_fails() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let mut r = Readiness::new();
        r.require_dir(tmp.path());
        let enforced = std::fs::write(tmp.path().join(".x"), b"").is_err();
        let result = r.check();
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        // Root bypasses permission bits; only assert when they are enforced.
        if !enforced {
            return;
        }
        assert!(result.is_err());
    }
}
