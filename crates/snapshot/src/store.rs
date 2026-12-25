//! Pluggable durable-storage backend for snapshots.
//!
//! A snapshot is a directory containing `manifest.json`, `memory.cow`, and
//! backend state sidecars (see the crate root). For local single-host
//! workloads, keeping those files on the VMM's local filesystem is
//! sufficient. For **production
//! deployments** — multi-region warm pools, cross-host failover,
//! deploy-and-redeploy without losing the warmed base image — the
//! snapshot needs to live somewhere durable that any host can pull it
//! from.
//!
//! This module is the abstraction layer. [`SnapshotStore`] is the
//! trait every backend implements; [`FsSnapshotStore`] is the
//! built-in local-filesystem implementation; the `s3` feature adds
//! [`S3SnapshotStore`] for AWS S3 / MinIO / Cloudflare R2 / Wasabi /
//! any other S3-compatible object store.
//!
//! ### Object layout
//!
//! For any backend, a snapshot id `N` is stored as named artifacts under a
//! per-snapshot prefix:
//!
//! ```text
//! <store-root>/snap-<N>/manifest.json
//! <store-root>/snap-<N>/memory.cow
//! <store-root>/snap-<N>/<backend-sidecar>...
//! ```
//!
//! - Filesystem backend: `<store-root>` is a host path; the blobs are
//!   files.
//! - S3 backend: artifacts are uploaded under an uncommitted staging prefix;
//!   a completion marker publishes that attempt without exposing partial
//!   uploads.
//!
//! ### Configuration via URI
//!
//! Stores are addressed by URI so a single `NANOVM_SNAPSHOT_STORE` env
//! var can select any backend at runtime:
//!
//! - `file:///var/lib/nanovm/snapshots`
//! - `s3://nanovm-prod-snapshots/`
//! - `s3://nanovm-snapshots/eu-west-1/`
//!
//! [`parse_store_uri`] is the entry point: it returns
//! [`StoreLocation::File`] or [`StoreLocation::S3`] which the caller
//! turns into a concrete `SnapshotStore` implementation. (We don't
//! build the `dyn` instance inline because the S3 path needs an
//! async runtime to construct, which is a control-plane concern,
//! not a snapshot-crate concern.)

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};

use thiserror::Error;

use crate::signing;
use crate::{Manifest, SnapshotError};

/// Snapshot id type. Mirrors `vm_core::SnapshotId(u64)` but kept here
/// as a primitive to avoid pulling `vm-core` into `snapshot` (which
/// would create a circular dep when `vm-core` itself uses snapshot
/// types).
pub type SnapshotIdNum = u64;

/// Errors produced by a [`SnapshotStore`] backend.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum StoreError {
    /// Snapshot id is not present in the backend.
    #[error("snapshot id {0} not found in store")]
    NotFound(SnapshotIdNum),
    /// The durable key is already occupied. Snapshots are immutable once
    /// published so a new guest can never overlay another snapshot's sidecars.
    #[error("snapshot id {0} is already present in the store")]
    Conflict(SnapshotIdNum),

    /// Local filesystem or transport-layer I/O failure.
    #[error("snapshot store io: {0}")]
    Io(#[from] io::Error),

    /// Wraps a manifest / backing-file format error so callers see
    /// store and format errors through one envelope.
    #[error("snapshot store format: {0}")]
    Format(#[from] SnapshotError),

    /// URI malformed (bad scheme, missing bucket, etc.).
    #[error("bad snapshot store URI: {0}")]
    BadUri(String),

    /// Network call to the backend failed. The string includes the
    /// backend-specific error message; callers should NOT match on
    /// it as a stable surface.
    #[error("snapshot store network: {0}")]
    Network(String),

    /// Backend rejected the request as unauthorized — bad credentials,
    /// IAM policy denying the action, signed-URL expiration, etc.
    #[error("snapshot store auth: {0}")]
    Auth(String),
}

/// Pluggable durable backend for snapshots.
///
/// All methods are SYNCHRONOUS. Async implementations (S3) wrap a
/// tokio runtime internally so callers can drive snapshot lifecycle
/// from the existing sync `Hypervisor` trait without async-flooding
/// the codebase. The trait is `Send + Sync` so an `Arc<dyn
/// SnapshotStore>` can be shared across handler threads.
pub trait SnapshotStore: Send + Sync + std::fmt::Debug {
    /// Upload every regular snapshot artifact in `src_dir` (manifest,
    /// backing file, and backend/device sidecars) under `snap_id`.
    /// An occupied id is rejected before any artifact is written; durable
    /// snapshot identities are immutable.
    fn put(&self, snap_id: SnapshotIdNum, src_dir: &Path) -> Result<(), StoreError>;

    /// Download the snapshot with id `snap_id` into the directory
    /// `dst_dir` (which the implementation creates if missing).
    /// After a successful return, all stored artifacts are present and ready
    /// for the local restore path.
    fn get(&self, snap_id: SnapshotIdNum, dst_dir: &Path) -> Result<(), StoreError>;

    /// Enumerate the snapshot ids currently in the store. Order is
    /// implementation-defined.
    fn list(&self) -> Result<Vec<SnapshotIdNum>, StoreError>;

    /// Delete the snapshot with id `snap_id`. Returns `Ok(())` if it
    /// didn't exist (idempotent — a redundant delete shouldn't
    /// fail).
    fn delete(&self, snap_id: SnapshotIdNum) -> Result<(), StoreError>;

    /// Human-readable identifier for log lines / dashboards
    /// (`"file:///.../snapshots"`, `"s3://bucket/"`).
    fn display(&self) -> String;

    /// Total number of bytes retained by `snap_id` in this store,
    /// summed across every artifact in its snapshot directory /
    /// prefix (manifest + backing file + sidecars).
    ///
    /// The sum excludes backend-internal bookkeeping (completion
    /// markers, staging directories), so the result is comparable
    /// across `FsSnapshotStore` and `S3SnapshotStore` for the same
    /// payload. Values exclude store-level overheads (block padding,
    /// erasure coding, replication) that the backend does not report.
    ///
    /// Returns `Err(StoreError::NotFound)` for any snapshot that is
    /// not committed — missing, partially uploaded, or in-flight.
    /// This invariant is load-bearing for the per-org byte-level
    /// storage cap: an admission check must never pre-charge an
    /// upload that has not yet committed.
    ///
    /// Used by the control plane to enforce per-org byte-level
    /// storage caps on admission to `POST /v1/vms/:id/snapshot`.
    fn size_bytes(&self, snap_id: SnapshotIdNum) -> Result<u64, StoreError>;
}

/// Built-in [`SnapshotStore`] backed by a local directory.
///
/// Every snapshot is a sub-directory named `snap-<id>`:
///
/// ```text
/// /<root>/snap-42/manifest.json
/// /<root>/snap-42/memory.cow
/// /<root>/snap-42/vcpu-0.json
/// /<root>/snap-42/machine.json
/// ```
///
/// `put` copies the manifest, backing file, and backend state sidecars into
/// the destination. `get` reads them out — the caller hands the
/// returned directory to the existing `Manifest::read_from_dir` path,
/// no changes to the restore code.
#[derive(Debug, Clone)]
pub struct FsSnapshotStore {
    root: PathBuf,
    publication: Arc<Mutex<()>>,
}

static FS_STAGING_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const FS_COMPLETION_MARKER: &str = ".complete";

impl FsSnapshotStore {
    /// Construct with the given root directory. The directory is
    /// created on first `put`; we don't `mkdir` here because callers
    /// may want to validate the path before writing anything.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            publication: Arc::new(Mutex::new(())),
        }
    }

    /// Path of the per-snapshot directory inside this store.
    fn snap_dir(&self, snap_id: SnapshotIdNum) -> PathBuf {
        self.root.join(format!("snap-{snap_id}"))
    }

    fn staging_dir(&self, snap_id: SnapshotIdNum) -> Result<PathBuf, StoreError> {
        for _ in 0..1024 {
            let sequence = FS_STAGING_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = self.root.join(format!(
                ".snap-{snap_id}.stage-{}-{}-{sequence}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(path),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(StoreError::Io(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate a unique filesystem snapshot staging directory",
        )))
    }

    fn cleanup_abandoned_stages(&self) -> Result<(), StoreError> {
        if !self.root.exists() {
            return Ok(());
        }
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let Some(owner_pid) = staging_owner_pid(&name.to_string_lossy()) else {
                continue;
            };
            if owner_pid == std::process::id() || process_is_alive(owner_pid) {
                continue;
            }
            fs::remove_dir_all(entry.path())?;
        }
        Ok(())
    }
}

fn staging_owner_pid(name: &str) -> Option<u32> {
    let (_, suffix) = name.split_once(".stage-")?;
    let (pid, _) = suffix.split_once('-')?;
    pid.parse().ok()
}

fn process_is_alive(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        Path::new("/proc").join(pid.to_string()).exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        true
    }
}

pub(crate) fn validate_downloaded_snapshot(
    snap_id: SnapshotIdNum,
    dir: &Path,
) -> Result<(), StoreError> {
    let manifest = Manifest::read_from_dir(dir)?;
    if manifest.snapshot_id != snap_id {
        return Err(SnapshotError::IdMismatch {
            manifest: manifest.snapshot_id,
            expected: snap_id,
        }
        .into());
    }
    // G10: snapshot signing is fail-closed in two directions.
    //   - When the deployment opts in (NANOVM_SNAPSHOT_SIGNING_KEY is
    //     set), every loaded manifest MUST verify: a missing
    //     `signature` is a hard MissingSignature, and a tag or digest
    //     mismatch is a SignatureMismatch. `verify_manifest` itself
    //     validates `backing_file` with `safe_backing_filename`
    //     before opening the file, so an attacker-controlled
    //     manifest cannot redirect the sha256 read.
    //   - When the manifest carries a signature but the deployment
    //     has not opted in, we still have no key to check with, so we
    //     accept it; an operator that wants enforcement sets the env
    //     var.
    if let Some(key) = signing::env_key().map_err(StoreError::from)? {
        signing::verify_manifest(&manifest, dir, &key)?;
    }
    Ok(())
}

impl SnapshotStore for FsSnapshotStore {
    fn put(&self, snap_id: SnapshotIdNum, src_dir: &Path) -> Result<(), StoreError> {
        self.put_with(snap_id, src_dir, |_| Ok(()))
    }

    fn get(&self, snap_id: SnapshotIdNum, dst_dir: &Path) -> Result<(), StoreError> {
        let src = self.snap_dir(snap_id);
        if !src.exists() || !is_committed_snapshot_dir(&src) {
            return Err(StoreError::NotFound(snap_id));
        }
        fs::create_dir_all(dst_dir)?;

        let mut manifest = Manifest::read_from_dir(&src)?;
        if !src.join(FS_COMPLETION_MARKER).exists() {
            manifest.snapshot_id = snap_id;
        }
        manifest.write_to_dir(dst_dir)?;

        for entry in fs::read_dir(&src)? {
            let entry = entry?;
            if !entry.file_type()?.is_file()
                || entry.file_name() == std::ffi::OsStr::new(Manifest::FILE_NAME)
                || entry.file_name() == std::ffi::OsStr::new(FS_COMPLETION_MARKER)
            {
                continue;
            }
            fs::copy(entry.path(), dst_dir.join(entry.file_name()))?;
        }
        validate_downloaded_snapshot(snap_id, dst_dir)?;
        Ok(())
    }

    fn list(&self) -> Result<Vec<SnapshotIdNum>, StoreError> {
        self.cleanup_abandoned_stages()?;
        if !self.root.exists() {
            return Ok(Vec::new());
        }
        let mut ids = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() || !is_committed_snapshot_dir(&entry.path()) {
                continue;
            }
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if let Some(rest) = s.strip_prefix("snap-") {
                if let Ok(id) = rest.parse::<u64>() {
                    ids.push(id);
                }
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }

    fn delete(&self, snap_id: SnapshotIdNum) -> Result<(), StoreError> {
        let dir = self.snap_dir(snap_id);
        if !dir.exists() {
            return Ok(());
        }
        fs::remove_dir_all(&dir)?;
        Ok(())
    }

    fn display(&self) -> String {
        format!("file://{}", self.root.display())
    }

    fn size_bytes(&self, snap_id: SnapshotIdNum) -> Result<u64, StoreError> {
        let dir = self.snap_dir(snap_id);
        if !dir.exists() || !is_committed_snapshot_dir(&dir) {
            return Err(StoreError::NotFound(snap_id));
        }
        let mut total: u64 = 0;
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            // Skip the completion marker — it's a bookkeeping
            // artifact that isn't part of the snapshot payload.
            if entry.file_name() == std::ffi::OsStr::new(FS_COMPLETION_MARKER) {
                continue;
            }
            total = total.saturating_add(entry.metadata()?.len());
        }
        Ok(total)
    }
}

fn is_committed_snapshot_dir(dir: &Path) -> bool {
    dir.join(FS_COMPLETION_MARKER).is_file() || Manifest::read_from_dir(dir).is_ok()
}

impl FsSnapshotStore {
    fn put_with(
        &self,
        snap_id: SnapshotIdNum,
        src_dir: &Path,
        before_publish: impl FnOnce(&Path) -> Result<(), StoreError>,
    ) -> Result<(), StoreError> {
        let _publication = self
            .publication
            .lock()
            .map_err(|_| StoreError::Io(io::Error::other("snapshot publication lock poisoned")))?;
        self.cleanup_abandoned_stages()?;
        let dst = self.snap_dir(snap_id);
        // Read manifest first so we know which backing file to copy.
        let mut manifest = Manifest::read_from_dir(src_dir)?;
        manifest.snapshot_id = snap_id;
        fs::create_dir_all(self.root.as_path())?;
        if dst.exists() {
            if is_committed_snapshot_dir(&dst) {
                return Err(StoreError::Conflict(snap_id));
            }
            if dst.is_dir() {
                fs::remove_dir_all(&dst)?;
            } else {
                return Err(StoreError::Conflict(snap_id));
            }
        }
        let staging = self.staging_dir(snap_id)?;

        let result = (|| -> Result<(), StoreError> {
            manifest.write_to_dir(&staging)?;
            for entry in fs::read_dir(src_dir)? {
                let entry = entry?;
                if !entry.file_type()?.is_file()
                    || entry.file_name() == std::ffi::OsStr::new(Manifest::FILE_NAME)
                {
                    continue;
                }
                fs::copy(entry.path(), staging.join(entry.file_name()))?;
            }
            // G10: sign the manifest once every artefact is in staging
            // but before the completion marker goes down. Fail-closed:
            // once the deployment opts in via
            // NANOVM_SNAPSHOT_SIGNING_KEY we always sign — if there
            // is no memory.cow to hash, we refuse to publish rather
            // than silently commit an unsigned snapshot the
            // corresponding get() will reject.
            if let Some(key) = signing::env_key().map_err(StoreError::from)? {
                let mut m = Manifest::read_from_dir(&staging)?;
                signing::sign_manifest(&mut m, &staging, &key)?;
                m.write_to_dir(&staging)?;
            }
            before_publish(&staging)?;
            fs::write(staging.join(FS_COMPLETION_MARKER), b"nanovm-snapshot-v1\n")?;
            for entry in fs::read_dir(&staging)? {
                let entry = entry?;
                if entry.file_type()?.is_file() {
                    fs::File::open(entry.path())?.sync_all()?;
                }
            }
            fs::File::open(&staging)?.sync_all()?;
            fs::rename(&staging, &dst).map_err(|error| {
                if error.kind() == io::ErrorKind::AlreadyExists {
                    StoreError::Conflict(snap_id)
                } else {
                    error.into()
                }
            })?;
            if let Ok(root) = fs::File::open(&self.root) {
                root.sync_all()?;
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&staging);
        }
        result
    }
}

/// Parsed snapshot-store URI. Concrete construction of an
/// [`S3SnapshotStore`] (when the `s3` feature is enabled) needs an
/// async runtime to wire up `aws-sdk-s3`, which is a control-plane
/// concern; the snapshot crate just identifies the shape of the URI
/// here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreLocation {
    /// `file:///abs/path/to/dir`
    File {
        /// Absolute path on the local filesystem.
        root: PathBuf,
    },
    /// `s3://bucket[/prefix]`
    S3 {
        /// Bucket name (no scheme, no slashes).
        bucket: String,
        /// Key prefix within the bucket (`""` if URI is bare
        /// `s3://bucket`). Trailing slash stripped.
        prefix: String,
    },
}

/// Parse a `file://` or `s3://` URI into a [`StoreLocation`].
///
/// Strict on shape:
///
/// - `file://` schemes must be absolute (`file:///var/...`); relative
///   paths are rejected because operators inevitably set them based
///   on the wrong cwd.
/// - `s3://` URIs must include a bucket and may include a prefix.
///   Trailing slashes on the prefix are normalized away so
///   `s3://b/` and `s3://b` are equivalent.
///
/// The `s3` feature isn't required to PARSE an s3 URI — that's pure
/// string handling. Constructing a working [`SnapshotStore`] from
/// the parsed s3 URI needs the feature.
pub fn parse_store_uri(uri: &str) -> Result<StoreLocation, StoreError> {
    if let Some(rest) = uri.strip_prefix("file://") {
        // Three slashes required: `file://` + `/abs/path` → `file:///abs/path`.
        if !rest.starts_with('/') {
            return Err(StoreError::BadUri(format!(
                "file:// URI must be absolute (file:///path/...), got {uri:?}"
            )));
        }
        return Ok(StoreLocation::File {
            root: PathBuf::from(rest),
        });
    }
    if let Some(rest) = uri.strip_prefix("s3://") {
        if rest.is_empty() {
            return Err(StoreError::BadUri(format!(
                "s3:// URI has no bucket: {uri:?}"
            )));
        }
        let (bucket, prefix) = match rest.split_once('/') {
            Some((b, p)) => (b, p.trim_end_matches('/').to_string()),
            None => (rest, String::new()),
        };
        if bucket.is_empty() {
            return Err(StoreError::BadUri(format!(
                "s3:// URI has empty bucket: {uri:?}"
            )));
        }
        return Ok(StoreLocation::S3 {
            bucket: bucket.to_string(),
            prefix,
        });
    }
    Err(StoreError::BadUri(format!(
        "unknown snapshot-store URI scheme; want file:// or s3://, got {uri:?}"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// Per-test unique temp dir so tests don't trip over each other
    /// when run in parallel.
    fn tmp_dir(label: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "rust-nano-vm-store-{}-{}-{}",
            label,
            std::process::id(),
            id,
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn make_src_snapshot(dir: &Path, snap_id: u64) -> Manifest {
        let mut m = Manifest::new(snap_id, 4096, 4096, 1);
        m.kernel_cmdline = "console=ttyS0".into();
        m.labels.insert("base".into(), "alpine:3.20".into());
        fs::create_dir_all(dir).unwrap();
        m.write_to_dir(dir).unwrap();
        // Synthetic backing file: 4 KiB of payload (1 page).
        let backing_path = m.backing_file_path(dir);
        let bytes: Vec<u8> = (0..4096u32).map(|i| (i & 0xff) as u8).collect();
        fs::write(&backing_path, &bytes).unwrap();
        fs::write(dir.join("vcpu-0.json"), b"{\"rip\":4096}").unwrap();
        fs::write(dir.join("machine.json"), b"{\"clock\":0}").unwrap();
        m
    }

    // ---- URI parser ---------------------------------------------------

    #[test]
    fn parse_file_uri_returns_absolute_path() {
        let loc = parse_store_uri("file:///var/lib/nanovm/snapshots").unwrap();
        assert_eq!(
            loc,
            StoreLocation::File {
                root: PathBuf::from("/var/lib/nanovm/snapshots"),
            }
        );
    }

    #[test]
    fn parse_file_uri_rejects_relative_path() {
        let err = parse_store_uri("file://relative/path").unwrap_err();
        assert!(matches!(err, StoreError::BadUri(_)), "got {err:?}");
    }

    #[test]
    fn parse_s3_uri_with_just_bucket() {
        let loc = parse_store_uri("s3://nanovm-snapshots").unwrap();
        assert_eq!(
            loc,
            StoreLocation::S3 {
                bucket: "nanovm-snapshots".into(),
                prefix: String::new(),
            }
        );
    }

    #[test]
    fn parse_s3_uri_with_prefix_trims_trailing_slash() {
        let loc = parse_store_uri("s3://nanovm-snapshots/prod/").unwrap();
        assert_eq!(
            loc,
            StoreLocation::S3 {
                bucket: "nanovm-snapshots".into(),
                prefix: "prod".into(),
            }
        );
    }

    #[test]
    fn parse_s3_uri_with_nested_prefix() {
        let loc = parse_store_uri("s3://b/prod/eu-west-1").unwrap();
        assert_eq!(
            loc,
            StoreLocation::S3 {
                bucket: "b".into(),
                prefix: "prod/eu-west-1".into(),
            }
        );
    }

    #[test]
    fn parse_s3_uri_rejects_empty_bucket() {
        let err = parse_store_uri("s3:///prefix").unwrap_err();
        assert!(matches!(err, StoreError::BadUri(_)));
    }

    #[test]
    fn parse_uri_rejects_unknown_scheme() {
        let err = parse_store_uri("gs://bucket/prefix").unwrap_err();
        assert!(matches!(err, StoreError::BadUri(_)));
    }

    // ---- FsSnapshotStore ---------------------------------------------

    #[test]
    fn fs_store_put_then_get_round_trips_manifest_and_backing_file() {
        let root = tmp_dir("rt");
        let store = FsSnapshotStore::new(&root);

        let src = tmp_dir("src");
        let original = make_src_snapshot(&src, 42);

        store.put(42, &src).expect("put");
        assert!(root.join("snap-42").join("manifest.json").exists());
        assert!(root.join("snap-42").join("memory.cow").exists());

        let dst = tmp_dir("dst");
        store.get(42, &dst).expect("get");

        let restored = Manifest::read_from_dir(&dst).unwrap();
        assert_eq!(restored, original);

        let restored_backing = fs::read(restored.backing_file_path(&dst)).unwrap();
        let original_backing = fs::read(original.backing_file_path(&src)).unwrap();
        assert_eq!(restored_backing, original_backing);
        assert_eq!(
            fs::read(dst.join("vcpu-0.json")).unwrap(),
            b"{\"rip\":4096}"
        );
        assert_eq!(
            fs::read(dst.join("machine.json")).unwrap(),
            b"{\"clock\":0}"
        );

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&src);
        let _ = fs::remove_dir_all(&dst);
    }

    #[test]
    fn fs_store_get_unknown_snapshot_returns_not_found() {
        let root = tmp_dir("nf");
        let store = FsSnapshotStore::new(&root);
        let dst = tmp_dir("nf-dst");
        let err = store.get(99, &dst).unwrap_err();
        assert!(matches!(err, StoreError::NotFound(99)), "got {err:?}");
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&dst);
    }

    #[test]
    fn fs_store_rejects_occupied_durable_id() {
        let root = tmp_dir("conflict");
        let store = FsSnapshotStore::new(&root);
        let src = tmp_dir("conflict-src");
        make_src_snapshot(&src, 4);
        store.put(4, &src).unwrap();

        let error = store.put(4, &src).unwrap_err();
        assert!(matches!(error, StoreError::Conflict(4)), "got {error:?}");
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&src);
    }

    #[test]
    fn fs_store_ignores_and_retries_incomplete_staging_directory() {
        let root = tmp_dir("staging-retry");
        fs::create_dir_all(&root).unwrap();
        let abandoned = root.join(".snap-22.stage-dead-pid-0");
        fs::create_dir_all(&abandoned).unwrap();
        fs::write(abandoned.join("manifest.json"), b"{partial").unwrap();

        let store = FsSnapshotStore::new(&root);
        assert_eq!(store.list().unwrap(), Vec::<u64>::new());
        let src = tmp_dir("staging-retry-src");
        make_src_snapshot(&src, 21);
        store.put(22, &src).unwrap();

        assert_eq!(store.list().unwrap(), vec![22]);
        assert!(
            abandoned.exists(),
            "staging cleanup must not remove foreign data"
        );
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&src);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fs_store_cleans_abandoned_stage_from_dead_process() {
        let root = tmp_dir("abandoned-stage");
        fs::create_dir_all(&root).unwrap();
        let abandoned = root.join(".snap-23.stage-4294967294-1-1");
        fs::create_dir_all(&abandoned).unwrap();
        fs::write(abandoned.join("memory.cow"), b"partial").unwrap();

        assert_eq!(
            FsSnapshotStore::new(&root).list().unwrap(),
            Vec::<u64>::new()
        );
        assert!(!abandoned.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn fs_store_interrupted_publish_leaves_no_public_or_staging_artifact() {
        let root = tmp_dir("interrupted");
        let src = tmp_dir("interrupted-src");
        make_src_snapshot(&src, 24);
        let store = FsSnapshotStore::new(&root);

        let error = store
            .put_with(24, &src, |staging| {
                assert!(staging.join(Manifest::FILE_NAME).is_file());
                Err(StoreError::Io(io::Error::other(
                    "injected upload interruption",
                )))
            })
            .unwrap_err();
        assert!(matches!(error, StoreError::Io(_)));
        assert_eq!(store.list().unwrap(), Vec::<u64>::new());
        assert!(
            fs::read_dir(&root).unwrap().all(|entry| entry.is_ok()
                && !entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with('.')),
            "failed upload left a staging directory"
        );

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&src);
    }

    #[test]
    fn fs_store_ignores_and_replaces_stale_uncommitted_final_directory() {
        let root = tmp_dir("stale-final");
        let stale = root.join("snap-77");
        fs::create_dir_all(&stale).unwrap();
        fs::write(stale.join(Manifest::FILE_NAME), b"{partial").unwrap();
        fs::write(stale.join("memory.cow"), b"partial").unwrap();

        let store = FsSnapshotStore::new(&root);
        assert!(store.list().unwrap().is_empty());
        let dst = tmp_dir("stale-final-dst");
        assert!(matches!(
            store.get(77, &dst).unwrap_err(),
            StoreError::NotFound(77)
        ));

        let src = tmp_dir("stale-final-src");
        make_src_snapshot(&src, 77);
        store.put(77, &src).unwrap();
        assert_eq!(store.list().unwrap(), vec![77]);
        assert_eq!(
            Manifest::read_from_dir(&root.join("snap-77"))
                .unwrap()
                .snapshot_id,
            77
        );

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&src);
        let _ = fs::remove_dir_all(&dst);
    }

    #[test]
    fn fs_store_repeated_put_get_delete_is_stable() {
        let root = tmp_dir("repeated");
        let src = tmp_dir("repeated-src");
        let dst = tmp_dir("repeated-dst");
        let store = FsSnapshotStore::new(&root);

        for id in 0..25 {
            let snapshot_id = 10_000 + id;
            make_src_snapshot(&src, snapshot_id);
            store.put(snapshot_id, &src).unwrap();
            let target = dst.join(snapshot_id.to_string());
            store.get(snapshot_id, &target).unwrap();
            assert_eq!(
                Manifest::read_from_dir(&target).unwrap().snapshot_id,
                snapshot_id
            );
            store.delete(snapshot_id).unwrap();
            assert!(store.list().unwrap().is_empty());
        }

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&src);
        let _ = fs::remove_dir_all(&dst);
    }

    #[test]
    fn fs_store_reads_legacy_rekeyed_export() {
        let root = tmp_dir("legacy");
        let legacy = root.join("snap-99");
        fs::create_dir_all(&legacy).unwrap();
        Manifest::new(42, 4096, 4096, 1)
            .write_to_dir(&legacy)
            .unwrap();

        let dst = tmp_dir("legacy-dst");
        FsSnapshotStore::new(&root).get(99, &dst).unwrap();
        assert_eq!(Manifest::read_from_dir(&dst).unwrap().snapshot_id, 99);

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&dst);
    }

    #[test]
    fn fs_store_rekeys_manifest_to_durable_id() {
        let root = tmp_dir("rekey");
        let store = FsSnapshotStore::new(&root);
        let src = tmp_dir("rekey-src");
        make_src_snapshot(&src, 42);

        store.put(99, &src).unwrap();
        let dst = tmp_dir("rekey-dst");
        store.get(99, &dst).unwrap();

        assert_eq!(Manifest::read_from_dir(&dst).unwrap().snapshot_id, 99);
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&src);
        let _ = fs::remove_dir_all(&dst);
    }

    #[test]
    fn fs_store_list_returns_sorted_ids() {
        let root = tmp_dir("list");
        let store = FsSnapshotStore::new(&root);

        // No directory yet — list returns empty, not an error.
        assert_eq!(store.list().unwrap(), Vec::<u64>::new());

        for id in [7, 3, 11, 1] {
            let src = tmp_dir(&format!("list-src-{id}"));
            make_src_snapshot(&src, id);
            store.put(id, &src).unwrap();
            let _ = fs::remove_dir_all(&src);
        }

        // Add some non-snapshot directories — should be ignored.
        fs::create_dir_all(root.join("not-a-snapshot")).unwrap();
        fs::create_dir_all(root.join("snap-not-numeric")).unwrap();

        let ids = store.list().unwrap();
        assert_eq!(ids, vec![1, 3, 7, 11]);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn fs_store_delete_is_idempotent() {
        let root = tmp_dir("del");
        let store = FsSnapshotStore::new(&root);

        let src = tmp_dir("del-src");
        make_src_snapshot(&src, 5);
        store.put(5, &src).unwrap();
        assert!(root.join("snap-5").exists());

        store.delete(5).expect("first delete");
        assert!(!root.join("snap-5").exists());

        // Second delete on a now-missing snapshot must succeed —
        // operators sometimes retry deletes and we don't want them
        // to see a spurious failure.
        store.delete(5).expect("idempotent delete");

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&src);
    }

    #[test]
    fn fs_store_display_is_file_uri() {
        let store = FsSnapshotStore::new("/var/lib/nanovm/snapshots");
        assert_eq!(store.display(), "file:///var/lib/nanovm/snapshots");
    }

    #[test]
    fn fs_store_size_bytes_sums_snapshot_artifacts() {
        let root = tmp_dir("size");
        let store = FsSnapshotStore::new(&root);
        let src = tmp_dir("size-src");
        make_src_snapshot(&src, 11);
        store.put(11, &src).unwrap();

        // make_src_snapshot writes: a manifest, a 4 KiB backing file,
        // a 12-byte vcpu-0.json and a 12-byte machine.json. Rather
        // than hard-code the manifest's size (which depends on the
        // serializer), assert the size is >= the known bytes and
        // within a sanity-sized upper bound.
        let total = store.size_bytes(11).expect("size");
        assert!(total >= 4096 + 12 + 12, "total = {total}");
        assert!(
            total < 64 * 1024,
            "sanity upper bound (manifest got huge?): {total}"
        );

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&src);
    }

    #[test]
    fn fs_store_size_bytes_returns_not_found_for_missing_snapshot() {
        let root = tmp_dir("size-missing");
        let store = FsSnapshotStore::new(&root);
        let err = store.size_bytes(999).expect_err("missing");
        assert!(matches!(err, StoreError::NotFound(999)), "got {err:?}");
    }

    #[test]
    fn fs_store_size_bytes_treats_uncommitted_snap_dir_as_missing() {
        // An on-disk `snap-<id>/` with neither the completion marker
        // nor a readable manifest is an aborted stage: admission
        // must not charge the org for it.
        let root = tmp_dir("size-uncommitted");
        let store = FsSnapshotStore::new(&root);
        let dir = root.join("snap-77");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("stray.bin"), b"\x00\x01\x02\x03").unwrap();
        let err = store.size_bytes(77).expect_err("uncommitted");
        assert!(matches!(err, StoreError::NotFound(77)), "got {err:?}");
        let _ = fs::remove_dir_all(&root);
    }
}
