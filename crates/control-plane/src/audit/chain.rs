//! Stopped rotation and verified restart for a private, local segment directory.
use rustix::fs::OFlags;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const MAX_LINE: usize = 65536;
const MAX_SEGMENTS: usize = 4096;

fn check(ok: bool, why: &'static str) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(io::Error::new(io::ErrorKind::InvalidData, why))
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    v: u8,
    seq: u64,
    prev: String,
    event: Value,
    digest: String,
}

#[derive(Debug)]
struct Head {
    seq: u64,
    digest: String,
}

impl Head {
    fn encode(&self, event: &Value) -> io::Result<(Self, Vec<u8>)> {
        check(event.is_object(), "expected an audit event object")?;
        let seq = self
            .seq
            .checked_add(1)
            .ok_or_else(|| io::Error::other("audit sequence exhausted"))?;
        let body = serde_json::to_vec(&("nanovm-audit-v1", seq, &self.digest, event))?;
        let mut digest = String::with_capacity(64);
        for byte in Sha256::digest(body) {
            use std::fmt::Write;
            write!(&mut digest, "{byte:02x}").expect("writing to a String cannot fail");
        }
        let mut bytes = serde_json::to_vec(&Row {
            v: 1,
            seq,
            prev: self.digest.clone(),
            event: event.clone(),
            digest: digest.clone(),
        })?;
        bytes.push(b'\n');
        check(bytes.len() <= MAX_LINE, "audit line exceeds limit")?;
        Ok((Self { seq, digest }, bytes))
    }

    fn scan(&mut self, file: &File, trusted: Option<(u64, &str)>) -> io::Result<u64> {
        let mut reader = BufReader::new(file);
        let mut bytes = Vec::new();
        let mut size = 0_u64;
        loop {
            bytes.clear();
            let count = reader
                .by_ref()
                .take(MAX_LINE as u64 + 1)
                .read_until(b'\n', &mut bytes)?;
            if count == 0 {
                return Ok(size);
            }
            check(
                count <= MAX_LINE && bytes.ends_with(b"\n"),
                "oversized or incomplete audit line",
            )?;
            let row: Row = serde_json::from_slice(&bytes)
                .map_err(|_| io::Error::other("invalid v1 audit record"))?;
            let (next, expected) = self.encode(&row.event)?;
            check(bytes == expected, "audit record or chain mismatch")?;
            if let Some((seq, digest)) = trusted {
                if seq == next.seq {
                    check(next.digest == digest, "trusted audit digest mismatch")?;
                }
            }
            *self = next;
            size += count as u64;
        }
    }
}

fn validate(meta: &fs::Metadata, dir: bool) -> io::Result<()> {
    check(
        meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o077 == 0,
        "audit paths must be private and owned by this account",
    )?;
    check(
        if dir {
            meta.is_dir()
        } else {
            meta.is_file() && meta.nlink() == 1
        },
        "unexpected audit path type or link count",
    )
}

fn segment(root: &Path, index: usize, create: bool) -> io::Result<(File, PathBuf)> {
    let path = root.join(format!("{index:06}.jsonl"));
    if !create {
        validate(&path.symlink_metadata()?, false)?;
    }
    let file = OpenOptions::new()
        .read(true)
        .append(true)
        .create_new(create)
        .mode(0o600)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(&path)?;
    validate(&file.metadata()?, false)?;
    if create {
        file.sync_all()?;
        File::open(root)?.sync_all()?;
    }
    Ok((file, path))
}

#[derive(Debug)]
pub(super) struct Chain {
    _lock: File,
    file: File,
    path: PathBuf,
    head: Head,
    size: u64,
    segments: usize,
    failed: bool,
}

impl Chain {
    pub(super) fn open(root: &Path, initialize: bool) -> io::Result<Self> {
        Self::load(root, initialize, None)
    }

    pub(super) fn verify_tip(root: &Path, seq: u64, digest: &str) -> io::Result<(u64, String)> {
        check(
            seq > 0
                && digest.len() == 64
                && digest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')),
            "expected positive audit sequence and 64 lowercase hex digits",
        )?;
        let log = Self::load(root, false, Some((seq, digest)))?;
        check(
            log.head.seq >= seq,
            "audit history ends before trusted sequence",
        )?;
        Ok((log.head.seq, log.head.digest))
    }

    fn load(root: &Path, initialize: bool, trusted: Option<(u64, &str)>) -> io::Result<Self> {
        validate(&root.symlink_metadata()?, true)?;
        let lock = OpenOptions::new()
            .read(true)
            .custom_flags((OFlags::NOFOLLOW | OFlags::DIRECTORY).bits() as i32)
            .open(root)?;
        validate(&lock.metadata()?, true)?;
        lock.try_lock().map_err(io::Error::other)?;
        let mut names = Vec::new();
        for entry in fs::read_dir(root)? {
            check(names.len() < MAX_SEGMENTS, "too many audit segments")?;
            names.push(entry?.file_name());
        }
        names.sort();
        let mut head = Head {
            seq: 0,
            digest: "0".repeat(64),
        };
        let count = names.len();
        let mut last = None;
        for (i, name) in names.iter().enumerate() {
            check(
                name.to_str() == Some(&format!("{:06}.jsonl", i + 1)),
                "unexpected entry or missing audit segment",
            )?;
            let (file, path) = segment(root, i + 1, false)?;
            let size = head.scan(&file, trusted)?;
            check(size > 0 || i + 1 == count, "empty historical segment")?;
            check(
                file.metadata()?.len() == size,
                "audit segment changed during verification",
            )?;
            last = Some((file, path, size));
        }
        let (file, path, size) = match last {
            Some(tuple) => tuple,
            None if initialize => {
                let (file, path) = segment(root, 1, true)?;
                (file, path, 0)
            }
            None => return Err(io::Error::other("no audit segments")),
        };
        // An earlier create may have been interrupted before directory sync.
        file.sync_all()?;
        lock.sync_all()?;
        Ok(Self {
            _lock: lock,
            file,
            path,
            head,
            size,
            segments: count.max(1),
            failed: false,
        })
    }

    pub(super) fn inspect(root: &Path, rotate: bool) -> io::Result<(u64, String)> {
        let log = Self::open(root, false)?;
        if rotate {
            check(log.size > 0, "active audit segment already empty")?;
            let next = log.segments + 1;
            check(next <= MAX_SEGMENTS, "audit segment limit reached")?;
            log.file.sync_all()?;
            // O_EXCL publishes an empty final segment atomically. No rename
            // window, copied tail, truncation or reset of the chain.
            segment(root, next, true)?;
        }
        Ok((log.head.seq, log.head.digest))
    }

    pub(super) fn append(&mut self, event: &Value) -> io::Result<()> {
        check(
            !self.failed,
            "audit appends stopped pending verified restart",
        )?;
        let (next, bytes) = self.head.encode(event)?;
        // Serialization accepts deeper nesting than replay. Also reject
        // numeric values that would not round-trip to the same canonical bytes.
        let decoded: Row = serde_json::from_slice(&bytes)?;
        check(
            serde_json::to_vec(&decoded)? == bytes[..bytes.len() - 1],
            "audit record cannot be replayed",
        )?;
        self.failed = true;
        let meta = self.file.metadata()?;
        validate(&meta, false)?;
        let current = self.path.symlink_metadata()?;
        check(
            meta.len() == self.size && current.dev() == meta.dev() && current.ino() == meta.ino(),
            "active audit segment replaced or resized",
        )?;
        self.file.write_all(&bytes)?;
        self.file.sync_data()?;
        self.head = next;
        self.size += bytes.len() as u64;
        self.failed = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit::AuditLog;
    use serde_json::json;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn directory() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    #[test]
    fn trusted_checkpoint_requires_its_original_prefix_and_a_valid_suffix() {
        let dir = directory();
        let root = dir.path();
        let check = |seq, digest: &str| AuditLog::check_chain_from_tip(root, seq, digest);
        let log = AuditLog::open_chain(root).unwrap();
        log.append(&json!({"event": 1}));
        drop(log);
        let (seq, digest) = AuditLog::check_chain(root, true).unwrap();
        assert!(check(0, &digest).is_err());
        assert!(check(seq, &"x".repeat(64)).is_err());
        assert!(check(seq, &"0".repeat(64)).is_err());
        assert_eq!(check(seq, &digest).unwrap(), (seq, digest.clone()));
        let log = AuditLog::open_chain(root).unwrap();
        log.append(&json!({"event": 2}));
        drop(log);
        let later = AuditLog::check_chain(root, false).unwrap();
        assert_eq!(check(seq, &digest).unwrap(), later);
        let tail = root.join("000002.jsonl");
        fs::write(&tail, b"torn").unwrap();
        assert!(check(seq, &digest).is_err());
        fs::remove_file(tail).unwrap();
        assert!(check(later.0, &later.1).is_err());
        assert_eq!(check(seq, &digest).unwrap(), (seq, digest));
    }

    #[test]
    fn concurrent_appends_restart_and_rotate_preserve_tip() {
        let dir = directory();
        let root = dir.path();
        let log = AuditLog::open_chain(root).unwrap();
        assert!(AuditLog::open_chain(root).is_err());
        assert!(AuditLog::check_chain(root, true).is_err());
        std::thread::scope(|scope| {
            for sender in 0..4 {
                let log = log.clone();
                scope.spawn(move || {
                    for i in 0..8 {
                        log.append(&json!({"sender":sender,"index":i}));
                    }
                });
            }
        });
        drop(log);
        let (seq, tip) = AuditLog::check_chain(root, true).unwrap();
        assert_eq!(seq, 32);
        assert!(AuditLog::check_chain(root, true).is_err());
        let log = AuditLog::open_chain(root).unwrap();
        log.append(&json!({"seq":4,"digest":"nested event fields cannot replace the envelope"}));
        drop(log);
        let row: Row =
            serde_json::from_slice(&fs::read(root.join("000002.jsonl")).unwrap()).unwrap();
        assert_eq!(row.seq, 33);
        assert_eq!(row.prev, tip);
        assert_eq!(row.event["seq"], 4);
        assert_eq!(
            AuditLog::check_chain(root, false).unwrap(),
            (33, row.digest)
        );
        fs::remove_file(root.join("000001.jsonl")).unwrap();
        assert!(AuditLog::open_chain(root).is_err());
    }

    #[test]
    fn full_history_checked_without_repair_or_migration() {
        let dir = directory();
        let root = dir.path();
        let log = AuditLog::open_chain(root).unwrap();
        log.append(&json!({"id":1}));
        log.append(&json!({"id":2}));
        drop(log);
        let file = root.join("000001.jsonl");
        let text = fs::read_to_string(&file).unwrap();
        for damaged in [
            text.trim_end().to_string(),
            format!("{text}{{"),
            text.replace("\"id\":1", "\"id\":0"),
            text.replace("\"seq\":2", "\"seq\":1"),
            text.replace("\"v\":1", "\"v\":2"),
            text.replace("\"v\":1", "\"v\":1,\"v\":1"),
            text.replace("\"id\":1", "\"id\":1,\"id\":1"),
            "{}\n".to_owned(),
            "x".repeat(MAX_LINE + 1),
        ] {
            assert_ne!(damaged, text);
            fs::write(&file, &damaged).unwrap();
            assert!(AuditLog::open_chain(root).is_err());
            assert_eq!(fs::read_to_string(&file).unwrap(), damaged);
        }
    }

    #[test]
    fn aliases_and_unexpected_entries_are_rejected() {
        let dir = directory();
        let root = dir.path();
        let other = tempfile::NamedTempFile::new().unwrap();
        let path = root.join("000001.jsonl");
        symlink(other.path(), &path).unwrap();
        assert!(Chain::open(root, true).is_err());
        fs::remove_file(&path).unwrap();
        fs::hard_link(other.path(), &path).unwrap();
        assert!(Chain::open(root, true).is_err());
        fs::remove_file(path).unwrap();
        fs::write(root.join("legacy.jsonl"), b"{}\n").unwrap();
        assert!(Chain::open(root, true).is_err());
    }

    #[test]
    fn rejected_input_does_not_disable_valid_appends() {
        let dir = directory();
        let mut chain = Chain::open(dir.path(), true).unwrap();
        assert!(chain
            .append(&json!({"field":"a".repeat(MAX_LINE)}))
            .is_err());
        assert!(chain.append(&json!(false)).is_err());
        let deep = (0..130).fold(Value::Null, |v, _| Value::Array(vec![v]));
        let mut event = json!({});
        event["nested"] = deep;
        assert!(chain.append(&event).is_err());
        assert_eq!(chain.file.metadata().unwrap().len(), 0);
        chain.append(&json!({"valid":true})).unwrap();
        drop(chain);
        assert_eq!(AuditLog::check_chain(dir.path(), false).unwrap().0, 1);
    }

    #[test]
    fn failed_write_latches_until_verified_restart() {
        let dir = directory();
        let mut log = Chain::open(dir.path(), true).unwrap();
        let writable = log.file.try_clone().unwrap();
        log.file = File::open(&log.path).unwrap();
        assert!(log.append(&json!({"id":0})).is_err());
        log.file = writable;
        assert!(log.append(&json!({"id":1})).is_err());
        assert_eq!(log.file.metadata().unwrap().len(), 0);
        drop(log);
        let mut log = Chain::open(dir.path(), false).unwrap();
        log.append(&json!({"id":2})).unwrap();
        let mut writer = OpenOptions::new().append(true).open(&log.path).unwrap();
        writer.write_all(b"{").unwrap();
        assert!(log.append(&json!({"id":3})).is_err());
        drop(log);
        assert!(Chain::open(dir.path(), false).is_err());
    }

    #[cfg(feature = "audit-sink")]
    #[test]
    fn raw_sink_independent_of_chain_health_and_saturation() {
        let dir = directory();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let log = AuditLog::open_chain(dir.path()).unwrap().with_sink(tx);
        let first = json!({"status":201});
        log.append(&first);
        log.append(&json!({"status":202}));
        assert_eq!(rx.try_recv().unwrap(), first);
        assert!(rx.try_recv().is_err());
        let path = dir.path().join("000001.jsonl");
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 2);
        fs::rename(&path, dir.path().join("unexpected")).unwrap();
        let after = json!({"status":204});
        log.append(&after);
        assert_eq!(rx.try_recv().unwrap(), after);
    }
}
