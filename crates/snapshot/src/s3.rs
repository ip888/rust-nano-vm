//! S3-backed [`SnapshotStore`].
//!
//! Built on `aws-sdk-s3`, the official AWS Rust SDK. Production
//! deployments inherit its credential chain: environment variables,
//! shared credentials files, IAM roles for EC2 / ECS / EKS, web
//! identity tokens (for IRSA), and SSO. That matters for paying
//! customers — they can deploy `nanovm-control-plane` on AWS,
//! attach an IAM role with `s3:PutObject` / `s3:GetObject` on one
//! bucket, and the snapshot lifecycle Just Works without any
//! long-lived credentials sitting on the host.
//!
//! Any S3-compatible service works via the
//! [`S3SnapshotStore::with_endpoint`] / `NANOVM_S3_ENDPOINT` knob:
//! MinIO for on-prem, Cloudflare R2 for cheap egress, Wasabi for
//! cold storage, etc.
//!
//! ### Object layout
//!
//! ```text
//! s3://<bucket>/<prefix>/.staging/snap-<id>/<attempt>/manifest.json
//! s3://<bucket>/<prefix>/.staging/snap-<id>/<attempt>/memory.cow
//! s3://<bucket>/<prefix>/.staging/snap-<id>/<attempt>/<backend-sidecar>
//! s3://<bucket>/<prefix>/snap-<id>/.complete
//! ```
//!
//! `.complete` contains the selected staging prefix. Listings, conflict
//! checks, reads, and deletes ignore staging attempts until that marker is
//! durably present, so a process crash cannot publish a partial artifact set.
//!
//! ### Threading model
//!
//! The [`SnapshotStore`] trait is sync. The SDK is async. To bridge
//! them this store owns a dedicated multi-thread tokio runtime and
//! `block_on`s every SDK call. Per-call cost is one thread context
//! switch — negligible next to S3's network latency.
//!
//! Callers driving the store from inside a tokio reactor (e.g. an
//! axum handler) MUST do it from a `spawn_blocking` context;
//! `block_on` inside the reactor would deadlock. The control-plane
//! integration handles this.

use std::fs;
use std::path::Path;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Mutex,
};

use aws_config::BehaviorVersion;
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::Client;
use tokio::runtime::Runtime;

use crate::store::{
    validate_downloaded_snapshot, SnapshotIdNum, SnapshotStore, StoreError, StoreLocation,
};
use crate::Manifest;

/// Conventional environment variable for overriding the S3 endpoint
/// — used by MinIO / R2 / Wasabi / etc. Empty / unset means "use the
/// SDK default" (AWS regional endpoint).
pub const ENV_ENDPOINT: &str = "NANOVM_S3_ENDPOINT";
const COMPLETION_MARKER: &str = ".complete";
static STAGING_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct CommittedSnapshot {
    prefix: String,
    legacy: bool,
}

/// [`SnapshotStore`] backed by an S3-compatible object store.
pub struct S3SnapshotStore {
    client: Client,
    bucket: String,
    prefix: String,
    runtime: Runtime,
    publication: Mutex<()>,
}

impl std::fmt::Debug for S3SnapshotStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3SnapshotStore")
            .field("bucket", &self.bucket)
            .field("prefix", &self.prefix)
            .finish()
    }
}

impl S3SnapshotStore {
    /// Build from a parsed [`StoreLocation::S3`]. Uses the SDK
    /// credential chain plus `NANOVM_S3_ENDPOINT` for a custom
    /// endpoint when set.
    pub fn from_location(loc: &StoreLocation) -> Result<Self, StoreError> {
        let StoreLocation::S3 { bucket, prefix } = loc else {
            return Err(StoreError::BadUri(format!(
                "S3SnapshotStore requires an s3:// URI, got {loc:?}"
            )));
        };
        let endpoint = std::env::var(ENV_ENDPOINT).ok().filter(|s| !s.is_empty());
        Self::new(bucket.clone(), prefix.clone(), endpoint)
    }

    /// Parse `uri` and construct directly. Convenience for callers
    /// that have a raw URI string.
    pub fn from_uri(uri: &str) -> Result<Self, StoreError> {
        let loc = crate::parse_store_uri(uri)?;
        Self::from_location(&loc)
    }

    /// Build with explicit bucket / prefix and an optional custom
    /// endpoint. Constructs the SDK client from the AWS credential
    /// chain.
    pub fn new(
        bucket: String,
        prefix: String,
        endpoint: Option<String>,
    ) -> Result<Self, StoreError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(StoreError::Io)?;

        let client = runtime.block_on(async {
            let mut loader = aws_config::defaults(BehaviorVersion::latest());
            if let Some(ref ep) = endpoint {
                loader = loader.endpoint_url(ep);
            }
            let config = loader.load().await;
            // Path-style addressing is the safe default for
            // S3-compatible services: AWS S3 supports both
            // virtual-hosted and path style, but MinIO / R2 /
            // Wasabi only reliably support path style.
            let mut s3_config = aws_sdk_s3::config::Builder::from(&config);
            if endpoint.is_some() {
                s3_config = s3_config.force_path_style(true);
            }
            Client::from_conf(s3_config.build())
        });

        Ok(Self {
            client,
            bucket,
            prefix,
            runtime,
            publication: Mutex::new(()),
        })
    }

    /// Build the S3 key for `relative` (e.g. `"snap-42/memory.cow"`)
    /// under this store's prefix. Handles the empty-prefix case so
    /// keys never start with `/`.
    fn join_key(&self, relative: &str) -> String {
        if self.prefix.is_empty() {
            relative.to_string()
        } else {
            format!("{}/{}", self.prefix, relative)
        }
    }

    fn completion_key(&self, snap_id: SnapshotIdNum) -> String {
        self.join_key(&format!("snap-{snap_id}/{COMPLETION_MARKER}"))
    }

    fn legacy_prefix(&self, snap_id: SnapshotIdNum) -> String {
        self.join_key(&format!("snap-{snap_id}/"))
    }

    fn staging_prefix(&self, snap_id: SnapshotIdNum) -> String {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let sequence = STAGING_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        self.join_key(&format!(
            ".staging/snap-{snap_id}/{}-{timestamp}-{sequence}/",
            std::process::id()
        ))
    }

    fn committed_id_from_key(&self, key: &str) -> Option<SnapshotIdNum> {
        let base = if self.prefix.is_empty() {
            String::new()
        } else {
            format!("{}/", self.prefix)
        };
        let relative = key.strip_prefix(&base)?;
        let remainder = relative.strip_prefix("snap-")?;
        let (id, marker) = remainder.split_once('/')?;
        if marker == COMPLETION_MARKER || marker == Manifest::FILE_NAME {
            id.parse().ok()
        } else {
            None
        }
    }

    async fn committed_snapshot(
        &self,
        snap_id: SnapshotIdNum,
    ) -> Result<CommittedSnapshot, StoreError> {
        let marker = self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(self.completion_key(snap_id))
            .send()
            .await;
        let marker = match marker {
            Ok(marker) => marker,
            Err(error) if is_no_such_key(&error) => {
                let legacy = self
                    .client
                    .get_object()
                    .bucket(&self.bucket)
                    .key(format!(
                        "{}{}",
                        self.legacy_prefix(snap_id),
                        Manifest::FILE_NAME
                    ))
                    .send()
                    .await;
                return match legacy {
                    Ok(_) => Ok(CommittedSnapshot {
                        prefix: self.legacy_prefix(snap_id),
                        legacy: true,
                    }),
                    Err(error) if is_no_such_key(&error) => Err(StoreError::NotFound(snap_id)),
                    Err(error) => Err(sdk_to_store_err("get legacy snapshot manifest", error)),
                };
            }
            Err(error) => return Err(sdk_to_store_err("get snapshot commit marker", error)),
        };
        let bytes = marker
            .body
            .collect()
            .await
            .map_err(|error| StoreError::Network(format!("commit marker body: {error}")))?
            .into_bytes();
        let prefix = String::from_utf8(bytes.to_vec()).map_err(|_| {
            StoreError::Network(format!(
                "snapshot {snap_id} commit marker is not valid UTF-8"
            ))
        })?;
        if prefix.is_empty() || !prefix.ends_with('/') {
            return Err(StoreError::Network(format!(
                "snapshot {snap_id} commit marker contains an invalid staging prefix"
            )));
        }
        let expected_base = self.join_key(&format!(".staging/snap-{snap_id}/"));
        if !prefix.starts_with(&expected_base) {
            return Err(StoreError::Network(format!(
                "snapshot {snap_id} commit marker points outside its staging namespace"
            )));
        }
        Ok(CommittedSnapshot {
            prefix,
            legacy: false,
        })
    }

    fn delete_prefix(&self, prefix: &str) -> Result<(), StoreError> {
        self.runtime.block_on(async {
            let mut continuation: Option<String> = None;
            loop {
                let mut request = self
                    .client
                    .list_objects_v2()
                    .bucket(&self.bucket)
                    .prefix(prefix);
                if let Some(token) = continuation {
                    request = request.continuation_token(token);
                }
                let listed = request
                    .send()
                    .await
                    .map_err(|e| sdk_to_store_err("list snapshot objects for delete", e))?;
                let mut delete = aws_sdk_s3::types::Delete::builder();
                let mut has_objects = false;
                for object in listed.contents() {
                    let Some(key) = object.key() else {
                        continue;
                    };
                    has_objects = true;
                    delete = delete.objects(
                        aws_sdk_s3::types::ObjectIdentifier::builder()
                            .key(key)
                            .build()
                            .map_err(|e| StoreError::Network(format!("oid build: {e}")))?,
                    );
                }
                if has_objects {
                    self.client
                        .delete_objects()
                        .bucket(&self.bucket)
                        .delete(
                            delete
                                .build()
                                .map_err(|e| StoreError::Network(format!("delete build: {e}")))?,
                        )
                        .send()
                        .await
                        .map_err(|e| sdk_to_store_err("delete snapshot objects", e))?;
                }
                continuation = listed.next_continuation_token().map(str::to_owned);
                if continuation.is_none() {
                    break;
                }
            }
            Ok(())
        })
    }
}

impl SnapshotStore for S3SnapshotStore {
    fn put(&self, snap_id: SnapshotIdNum, src_dir: &Path) -> Result<(), StoreError> {
        let _publication = self
            .publication
            .lock()
            .map_err(|_| StoreError::Network("snapshot publication lock poisoned".to_owned()))?;
        let mut manifest = Manifest::read_from_dir(src_dir)?;
        manifest.snapshot_id = snap_id;
        // G10: fail-closed — if signing is enabled, sign the manifest
        // over the local source memory.cow BEFORE serializing. A
        // misconfiguration (signing enabled but no backing file in
        // src_dir) refuses the publish rather than silently committing
        // an unsigned manifest that the matching get() will reject
        // with MissingSignature.
        if let Some(key) = crate::signing::env_key()? {
            crate::signing::sign_manifest(&mut manifest, src_dir, &key)?;
        }
        let manifest_bytes = manifest.to_json_pretty()?;
        let mut artifacts = Vec::new();
        for entry in fs::read_dir(src_dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_file()
                || entry.file_name() == std::ffi::OsStr::new(Manifest::FILE_NAME)
            {
                continue;
            }
            artifacts.push(entry);
        }
        let completion_key = self.completion_key(snap_id);
        match self.runtime.block_on(self.committed_snapshot(snap_id)) {
            Ok(_) => return Err(StoreError::Conflict(snap_id)),
            Err(StoreError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }

        let staging_prefix = self.staging_prefix(snap_id);
        let uploaded = self.runtime.block_on(async {
            self.client
                .put_object()
                .bucket(&self.bucket)
                .key(format!("{staging_prefix}{}", Manifest::FILE_NAME))
                .body(ByteStream::from(manifest_bytes))
                .content_type("application/json")
                .send()
                .await
                .map_err(|e| sdk_to_store_err("put manifest", e))?;

            for artifact in artifacts {
                let file_name = artifact.file_name().to_string_lossy().into_owned();
                let body = ByteStream::from_path(artifact.path())
                    .await
                    .map_err(|e| StoreError::Io(std::io::Error::other(e)))?;
                self.client
                    .put_object()
                    .bucket(&self.bucket)
                    .key(format!("{staging_prefix}{file_name}"))
                    .body(body)
                    .content_type("application/octet-stream")
                    .send()
                    .await
                    .map_err(|e| sdk_to_store_err("put snapshot artifact", e))?;
            }
            Ok::<_, StoreError>(())
        });
        if let Err(error) = uploaded {
            let _ = self.delete_prefix(&staging_prefix);
            return Err(error);
        }

        let commit_result = self.runtime.block_on(async {
            self.client
                .put_object()
                .bucket(&self.bucket)
                .key(&completion_key)
                .body(ByteStream::from(staging_prefix.as_bytes().to_vec()))
                .content_type("text/plain")
                .send()
                .await
                .map_err(|e| sdk_to_store_err("publish snapshot commit marker", e))
        });
        if let Err(error) = commit_result {
            let marker = self.runtime.block_on(async {
                self.client
                    .get_object()
                    .bucket(&self.bucket)
                    .key(&completion_key)
                    .send()
                    .await
            });
            match marker {
                Ok(_) => return Ok(()),
                Err(check) if is_no_such_key(&check) => {
                    let _ = self.delete_prefix(&staging_prefix);
                    return Err(error);
                }
                Err(check) => {
                    return Err(sdk_to_store_err(
                        "verify snapshot commit marker after publish error",
                        check,
                    ));
                }
            }
        }
        Ok(())
    }

    fn get(&self, snap_id: SnapshotIdNum, dst_dir: &Path) -> Result<(), StoreError> {
        fs::create_dir_all(dst_dir)?;

        self.runtime.block_on(async {
            let committed = self.committed_snapshot(snap_id).await?;
            let snapshot_prefix = committed.prefix.clone();
            let manifest_key = format!("{snapshot_prefix}{}", Manifest::FILE_NAME);
            let manifest_resp = match self
                .client
                .get_object()
                .bucket(&self.bucket)
                .key(&manifest_key)
                .send()
                .await
            {
                Ok(r) => r,
                Err(err) => {
                    return Err(sdk_to_store_err(
                        "get manifest from committed staging prefix",
                        err,
                    ));
                }
            };
            let manifest_bytes = manifest_resp
                .body
                .collect()
                .await
                .map_err(|e| StoreError::Network(format!("manifest body: {e}")))?
                .into_bytes();
            let mut manifest = Manifest::from_json(&manifest_bytes)?;
            if committed.legacy {
                manifest.snapshot_id = snap_id;
            }
            manifest.write_to_dir(dst_dir)?;

            // 2. Pull every artifact beneath this snapshot prefix. This
            // includes memory plus vCPU, machine, and device sidecars without
            // coupling the store to a particular backend or JDK.
            let mut continuation: Option<String> = None;
            loop {
                let mut list = self
                    .client
                    .list_objects_v2()
                    .bucket(&self.bucket)
                    .prefix(&snapshot_prefix);
                if let Some(token) = continuation {
                    list = list.continuation_token(token);
                }
                let listed = list
                    .send()
                    .await
                    .map_err(|e| sdk_to_store_err("list snapshot artifacts", e))?;
                for object in listed.contents() {
                    let Some(key) = object.key() else { continue };
                    if key == manifest_key {
                        continue;
                    }
                    let relative = key.strip_prefix(&snapshot_prefix).ok_or_else(|| {
                        StoreError::Network(format!(
                            "snapshot store returned key outside requested prefix: {key}"
                        ))
                    })?;
                    if relative.is_empty() || relative.contains('/') {
                        continue;
                    }
                    let artifact = self
                        .client
                        .get_object()
                        .bucket(&self.bucket)
                        .key(key)
                        .send()
                        .await
                        .map_err(|e| sdk_to_store_err("get snapshot artifact", e))?;
                    let mut byte_stream = artifact.body;
                    let mut out = std::fs::File::create(dst_dir.join(relative))?;
                    while let Some(chunk) = byte_stream
                        .try_next()
                        .await
                        .map_err(|e| StoreError::Network(format!("artifact chunk: {e}")))?
                    {
                        std::io::Write::write_all(&mut out, &chunk)?;
                    }
                }
                continuation = listed.next_continuation_token().map(str::to_owned);
                if continuation.is_none() {
                    break;
                }
            }
            Ok(())
        })?;
        validate_downloaded_snapshot(snap_id, dst_dir)?;
        Ok(())
    }

    fn list(&self) -> Result<Vec<SnapshotIdNum>, StoreError> {
        let prefix = if self.prefix.is_empty() {
            String::new()
        } else {
            format!("{}/", self.prefix)
        };

        self.runtime.block_on(async {
            let mut ids = Vec::new();
            let mut continuation: Option<String> = None;
            loop {
                let mut req = self
                    .client
                    .list_objects_v2()
                    .bucket(&self.bucket)
                    .prefix(prefix.clone());
                if let Some(token) = continuation {
                    req = req.continuation_token(token);
                }
                let resp = req
                    .send()
                    .await
                    .map_err(|e| sdk_to_store_err("list snapshots", e))?;
                for object in resp.contents() {
                    if let Some(id) = object.key().and_then(|key| self.committed_id_from_key(key)) {
                        ids.push(id);
                    }
                }
                continuation = resp.next_continuation_token().map(|s| s.to_string());
                if continuation.is_none() {
                    break;
                }
            }
            ids.sort_unstable();
            ids.dedup();
            Ok(ids)
        })
    }

    fn delete(&self, snap_id: SnapshotIdNum) -> Result<(), StoreError> {
        let _publication = self
            .publication
            .lock()
            .map_err(|_| StoreError::Network("snapshot publication lock poisoned".to_owned()))?;
        let committed = match self.runtime.block_on(self.committed_snapshot(snap_id)) {
            Ok(committed) => committed,
            Err(StoreError::NotFound(_)) => return Ok(()),
            Err(error) => return Err(error),
        };
        self.runtime
            .block_on(async {
                self.client
                    .delete_object()
                    .bucket(&self.bucket)
                    .key(self.completion_key(snap_id))
                    .send()
                    .await
            })
            .map_err(|e| sdk_to_store_err("delete snapshot commit marker", e))?;
        self.delete_prefix(&committed.prefix)
    }

    fn display(&self) -> String {
        if self.prefix.is_empty() {
            format!("s3://{}", self.bucket)
        } else {
            format!("s3://{}/{}", self.bucket, self.prefix)
        }
    }

    fn size_bytes(&self, snap_id: SnapshotIdNum) -> Result<u64, StoreError> {
        self.runtime.block_on(async {
            // Resolve the committed prefix via the commit marker — the
            // same path get()/delete() use — so a snapshot that is
            // uploaded but not yet committed reads as NotFound. That
            // matches FsSnapshotStore::size_bytes (which only counts
            // committed snap dirs) and keeps the admission cap from
            // pre-charging an in-flight publish.
            let committed = self.committed_snapshot(snap_id).await?;
            // Legacy layouts store the commit marker inside the same
            // prefix as the committed artifacts; modern layouts keep
            // it outside, under `snap-<id>/.complete`. Exclude the
            // marker key either way so size_bytes is layout-agnostic
            // and matches FsSnapshotStore (which skips the local
            // `.complete` marker).
            let marker_key = self.completion_key(snap_id);
            let mut total: u64 = 0;
            let mut continuation: Option<String> = None;
            loop {
                let mut req = self
                    .client
                    .list_objects_v2()
                    .bucket(&self.bucket)
                    .prefix(committed.prefix.clone());
                if let Some(token) = continuation {
                    req = req.continuation_token(token);
                }
                let resp = req
                    .send()
                    .await
                    .map_err(|e| sdk_to_store_err("list snapshot artifacts for size", e))?;
                for object in resp.contents() {
                    if object.key() == Some(marker_key.as_str()) {
                        continue;
                    }
                    let size = u64::try_from(object.size().unwrap_or(0)).unwrap_or(0);
                    total = total.saturating_add(size);
                }
                continuation = resp.next_continuation_token().map(|s| s.to_string());
                if continuation.is_none() {
                    break;
                }
            }
            Ok(total)
        })
    }
}

/// Translate an SDK error into a [`StoreError`]. Today we
/// distinguish auth from generic network failures by inspecting the
/// HTTP status; everything else goes under `Network`.
fn sdk_to_store_err<E: std::fmt::Display>(op: &'static str, err: E) -> StoreError {
    let msg = format!("{op}: {err}");
    let lower = msg.to_ascii_lowercase();
    if lower.contains("forbidden")
        || lower.contains("access denied")
        || lower.contains("invalidaccesskeyid")
        || lower.contains("signaturedoesnotmatch")
    {
        StoreError::Auth(msg)
    } else {
        StoreError::Network(msg)
    }
}

/// Heuristic for "object missing" responses. The SDK exposes this
/// through `NoSuchKey` on `GetObject` and a generic service error
/// otherwise; we inspect the rendered error string because the
/// typed variants are quite verbose and easy to get wrong.
fn is_no_such_key<E: std::fmt::Debug + std::fmt::Display>(err: &E) -> bool {
    let s = format!("{err:?} {err}");
    let l = s.to_ascii_lowercase();
    l.contains("nosuchkey") || l.contains("not found") || l.contains("404")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::parse_store_uri;

    // Network-touching round-trips are integration tests gated on
    // MinIO env vars. The unit suite covers the pure logic only:
    // construction does not fail, key-building stays consistent,
    // display() is correct.

    fn s3_loc(uri: &str) -> StoreLocation {
        parse_store_uri(uri).expect("parse")
    }

    #[test]
    fn construction_with_only_bucket_succeeds() {
        let store =
            S3SnapshotStore::from_location(&s3_loc("s3://nanovm-snapshots")).expect("construct");
        assert_eq!(store.display(), "s3://nanovm-snapshots");
    }

    #[test]
    fn construction_with_prefix_succeeds() {
        let store = S3SnapshotStore::from_location(&s3_loc("s3://nanovm/prod/eu-west-1"))
            .expect("construct");
        assert_eq!(store.display(), "s3://nanovm/prod/eu-west-1");
    }

    #[test]
    fn construction_from_uri_round_trips() {
        let store = S3SnapshotStore::from_uri("s3://nanovm-snapshots/prod").expect("construct");
        assert_eq!(store.display(), "s3://nanovm-snapshots/prod");
    }

    #[test]
    fn construction_rejects_file_location() {
        let err = S3SnapshotStore::from_location(&StoreLocation::File {
            root: "/tmp/x".into(),
        })
        .unwrap_err();
        assert!(matches!(err, StoreError::BadUri(_)), "got {err:?}");
    }

    #[test]
    fn key_layout_without_prefix() {
        let store = S3SnapshotStore::from_uri("s3://b").unwrap();
        assert_eq!(store.completion_key(42), "snap-42/.complete");
        assert_eq!(store.join_key("snap-42/memory.cow"), "snap-42/memory.cow");
    }

    #[test]
    fn key_layout_with_prefix() {
        let store = S3SnapshotStore::from_uri("s3://b/prod/eu-west-1").unwrap();
        assert_eq!(store.completion_key(42), "prod/eu-west-1/snap-42/.complete");
    }

    #[test]
    fn only_completion_markers_publish_snapshot_ids() {
        let store = S3SnapshotStore::from_uri("s3://b/prod").unwrap();
        assert_eq!(
            store.committed_id_from_key("prod/snap-42/.complete"),
            Some(42)
        );
        assert_eq!(
            store.committed_id_from_key("prod/.staging/snap-42/pid/manifest.json"),
            None
        );
        assert_eq!(
            store.committed_id_from_key("prod/snap-42/manifest.json"),
            Some(42)
        );
    }

    #[test]
    fn sdk_to_store_err_classifies_auth_paths() {
        let err = sdk_to_store_err("op", "Forbidden: access denied");
        assert!(matches!(err, StoreError::Auth(_)), "got {err:?}");
        let err = sdk_to_store_err("op", "SignatureDoesNotMatch");
        assert!(matches!(err, StoreError::Auth(_)), "got {err:?}");
        let err = sdk_to_store_err("op", "503 Service Unavailable");
        assert!(matches!(err, StoreError::Network(_)), "got {err:?}");
    }
}
