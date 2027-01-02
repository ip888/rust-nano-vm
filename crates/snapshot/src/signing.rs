//! Opt-in HMAC-SHA256 signing for snapshot manifests (threat-model G10).
//!
//! A host-local attacker who can replace a snapshot image on disk can
//! cause the VMM to restore from attacker-chosen RAM. The
//! [`BackingFileHeader`] (`crates/snapshot/src/lib.rs`) has a magic and a
//! geometry sanity check, but no cryptographic integrity. This module
//! adds a detached signature in the manifest covering both the manifest
//! JSON and the sha256 of `memory.cow`, enforced on every
//! [`SnapshotStore`](crate::SnapshotStore) `put` and `get` when the
//! deployment opts in by setting `NANOVM_SNAPSHOT_SIGNING_KEY`.
//!
//! Scope and non-goals:
//!
//! - **Opt-in by env.** If `NANOVM_SNAPSHOT_SIGNING_KEY` is unset, writes
//!   emit unsigned manifests (as today) and reads accept them. A
//!   deployment that wants enforcement sets the env var once and both
//!   sides pick it up.
//! - **HMAC, not asymmetric.** The signing key is a shared secret held
//!   by every control-plane replica. All key holders can sign. The
//!   authenticated data excludes VM state sidecars. Protect the entire
//!   snapshot directory and its parent through restore.
//! - **Backward compatible.** The signature fields on
//!   [`Manifest`](crate::Manifest) are `Option<...>` with serde
//!   defaults, so manifests written by older versions parse unchanged.
//!   When the env key is set, we refuse to load a manifest that has no
//!   signature (fail-closed).
//!
//! Format:
//!
//! - `memory_cow_sha256`: lowercase hex of `SHA256(memory.cow)`.
//! - `signature.algo`: `"hmac-sha256"`.
//! - `signature.value`: lowercase hex of `HMAC-SHA256(key, canonical_bytes)`.
//! - `canonical_bytes`: the manifest serialized as compact JSON with
//!   the `signature` field OMITTED (not emitted as `null` — the
//!   field is `Option<ManifestSignature>` with
//!   `skip_serializing_if = "Option::is_none"`) and every other field
//!   (including `memory_cow_sha256`) populated. Deterministic because
//!   `BTreeMap` orders its keys and `serde_json::to_vec` emits struct
//!   fields in declaration order. A second-language verifier
//!   reproduces this by serializing the struct with the `signature`
//!   key dropped (not `null`).
//!
//! Verification is constant-time (`subtle::ConstantTimeEq`); any
//! mismatch, missing field, or algorithm we do not recognize is a hard
//! error.

use std::env;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use hmac::{Mac, SimpleHmac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::{Manifest, SnapshotError};

/// Environment variable that holds the base64-encoded HMAC-SHA256
/// signing key. Must decode to at least 32 bytes; shorter keys are
/// rejected at env-load time to keep operators from accidentally
/// deploying a weak key.
pub const SIGNING_KEY_ENV: &str = "NANOVM_SNAPSHOT_SIGNING_KEY";

/// Minimum accepted HMAC-SHA256 key length. 32 bytes matches the block
/// output of SHA-256; shorter keys cut the keyed-hash security margin
/// without buying anything.
pub const MIN_KEY_LEN: usize = 32;

/// Signature algorithm identifier. Serializes as the kebab-case string
/// so a human reading `manifest.json` sees `"hmac-sha256"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SignatureAlgo {
    /// HMAC with SHA-256; see module docs for the covered byte range.
    HmacSha256,
}

/// Detached signature attached to a [`Manifest`]. See module docs for
/// the exact covered bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestSignature {
    /// Which algorithm produced [`Self::value`].
    pub algo: SignatureAlgo,
    /// Lowercase hex of the signature tag.
    pub value: String,
}

/// Load the HMAC key from [`SIGNING_KEY_ENV`], returning `Ok(None)` when
/// the env var is unset or empty. Short / undecodable keys return an
/// error so misconfiguration fails loudly at startup rather than at the
/// first snapshot read.
pub fn env_key() -> Result<Option<Vec<u8>>, SnapshotError> {
    let raw = match env::var(SIGNING_KEY_ENV) {
        Ok(value) => value,
        Err(env::VarError::NotPresent) => return Ok(None),
        Err(env::VarError::NotUnicode(_)) => {
            return Err(SnapshotError::Signing {
                reason: format!("{SIGNING_KEY_ENV} must be UTF-8 base64"),
            })
        }
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let decoded = B64.decode(trimmed).map_err(|e| SnapshotError::Signing {
        reason: format!("{SIGNING_KEY_ENV} is not valid base64: {e}"),
    })?;
    if decoded.len() < MIN_KEY_LEN {
        return Err(SnapshotError::Signing {
            reason: format!(
                "{SIGNING_KEY_ENV} must decode to at least {MIN_KEY_LEN} bytes (got {})",
                decoded.len()
            ),
        });
    }
    Ok(Some(decoded))
}

/// Hex-encode a byte slice with lowercase digits. Avoids pulling in the
/// `hex` crate for one function.
fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Decode a lowercase-hex string; returns `None` on any non-hex byte or
/// odd length.
fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    for chunk in bytes.chunks(2) {
        let hi = hex_nibble(chunk[0])?;
        let lo = hex_nibble(chunk[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Validate that `Manifest::backing_file` names a plain file inside
/// the snapshot directory — no absolute paths, no `..`, no NULs. The
/// manifest is attacker-controlled JSON (a tenant or a tampered store
/// can set the field to anything), so the path we hand to `File::open`
/// in the signing path must be constrained; otherwise an operator who
/// enables signing is handed a path-traversal primitive. The default
/// value `"memory.cow"` and anything of the same shape passes.
pub(crate) fn safe_backing_filename(name: &str) -> Result<(), SnapshotError> {
    let path = Path::new(name);
    if name.is_empty()
        || name.contains('\0')
        || name.contains('/')
        || name.contains('\\')
        || path.is_absolute()
        || path
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err(SnapshotError::Signing {
            reason: format!(
                "manifest backing_file must be a simple filename inside the snapshot \
                 directory, got {name:?}"
            ),
        });
    }
    Ok(())
}

/// Backing-file path resolved for signing / verifying. Validates
/// [`Manifest::backing_file`] with [`safe_backing_filename`] before
/// joining, so an attacker-controlled manifest cannot escape `dir`.
fn backing_file_for_signing(
    manifest: &Manifest,
    dir: &Path,
) -> Result<std::path::PathBuf, SnapshotError> {
    safe_backing_filename(&manifest.backing_file)?;
    Ok(manifest.backing_file_path(dir))
}

/// Compute SHA-256 of the file at `path`, streamed through an 8 KiB
/// buffer so a multi-GiB backing file does not need to live in memory.
pub fn sha256_file(path: &Path) -> Result<[u8; 32], SnapshotError> {
    let file = File::open(path)?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}

/// Serialize `manifest` with `signature: None` into canonical (compact)
/// JSON. Used both when signing (to produce the covered bytes) and when
/// verifying (to reproduce them). Not pretty-printed, to keep the
/// canonical form stable across formatter changes.
fn canonical_bytes(manifest: &Manifest) -> Result<Vec<u8>, SnapshotError> {
    let mut m = manifest.clone();
    m.signature = None;
    Ok(serde_json::to_vec(&m)?)
}

/// Compute the HMAC-SHA256 tag of `canonical_bytes(manifest)` with `key`.
fn hmac_sha256(key: &[u8], msg: &[u8]) -> Result<[u8; 32], SnapshotError> {
    let mut mac = <SimpleHmac<Sha256> as hmac::KeyInit>::new_from_slice(key).map_err(|e| {
        SnapshotError::Signing {
            reason: format!("hmac key: {e}"),
        }
    })?;
    mac.update(msg);
    Ok(mac.finalize().into_bytes().into())
}

/// Sign `manifest` in place: compute the memory.cow sha256, set
/// [`Manifest::memory_cow_sha256`], compute the HMAC over the canonical
/// bytes, and set [`Manifest::signature`]. `dir` is the snapshot
/// directory holding the backing file; its resolved path is
/// constrained by [`safe_backing_filename`] so an attacker-controlled
/// manifest cannot redirect the sha256 read to a file outside `dir`.
///
/// The backing file must exist. If it does not, the manifest is left
/// unchanged and the error is propagated — callers that write the
/// backing file lazily should only sign after the write completes.
pub fn sign_manifest(manifest: &mut Manifest, dir: &Path, key: &[u8]) -> Result<(), SnapshotError> {
    let backing = backing_file_for_signing(manifest, dir)?;
    let hash = sha256_file(&backing)?;
    manifest.memory_cow_sha256 = Some(hex_encode(&hash));
    let bytes = canonical_bytes(manifest)?;
    let tag = hmac_sha256(key, &bytes)?;
    manifest.signature = Some(ManifestSignature {
        algo: SignatureAlgo::HmacSha256,
        value: hex_encode(&tag),
    });
    Ok(())
}

/// Verify `manifest` against `dir` and `key`:
///
/// 1. `signature` present and uses an algorithm we recognize.
/// 2. `memory_cow_sha256` present and matches the SHA-256 of the file
///    on disk (so a stale manifest cannot cover a swapped image).
/// 3. HMAC over the canonical bytes matches, in constant time.
///
/// Any missing field is a hard error — callers must gate this call on
/// "env key is set"; see [`SnapshotError::MissingSignature`].
pub fn verify_manifest(manifest: &Manifest, dir: &Path, key: &[u8]) -> Result<(), SnapshotError> {
    debug_assert!(
        !key.is_empty(),
        "verify_manifest called with an empty key; the caller must have an \
         opt-in gate"
    );
    let signature = manifest
        .signature
        .as_ref()
        .ok_or(SnapshotError::MissingSignature)?;
    // Enumerated match rather than a refutable `let` so adding a new
    // algorithm is a compile-time failure, not silent acceptance.
    match signature.algo {
        SignatureAlgo::HmacSha256 => {}
    }
    let claimed_hash =
        manifest
            .memory_cow_sha256
            .as_deref()
            .ok_or_else(|| SnapshotError::Signing {
                reason: "manifest has signature but no memory_cow_sha256".to_owned(),
            })?;
    let claimed_hash_bytes = hex_decode(claimed_hash).ok_or_else(|| SnapshotError::Signing {
        reason: "memory_cow_sha256 is not hex".to_owned(),
    })?;
    if claimed_hash_bytes.len() != 32 {
        return Err(SnapshotError::Signing {
            reason: format!(
                "memory_cow_sha256 must be 32 bytes (got {})",
                claimed_hash_bytes.len()
            ),
        });
    }
    let backing = backing_file_for_signing(manifest, dir)?;
    let actual_hash = sha256_file(&backing)?;
    if actual_hash.ct_eq(&claimed_hash_bytes[..]).unwrap_u8() == 0 {
        return Err(SnapshotError::SignatureMismatch {
            reason: "memory.cow sha256 does not match manifest".to_owned(),
        });
    }

    let expected_tag = hex_decode(&signature.value).ok_or_else(|| SnapshotError::Signing {
        reason: "signature value is not hex".to_owned(),
    })?;
    if expected_tag.len() != 32 {
        return Err(SnapshotError::Signing {
            reason: format!(
                "hmac-sha256 tag must be 32 bytes (got {})",
                expected_tag.len()
            ),
        });
    }
    let canonical = canonical_bytes(manifest)?;
    let actual_tag = hmac_sha256(key, &canonical)?;
    if actual_tag.ct_eq(&expected_tag[..]).unwrap_u8() == 0 {
        return Err(SnapshotError::SignatureMismatch {
            reason: "hmac tag does not match".to_owned(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn tmp_dir(label: &str) -> PathBuf {
        let id = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "rust-nano-vm-signing-{label}-{}-{id}",
            std::process::id(),
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_memory_cow(dir: &Path, bytes: &[u8]) {
        let mut f = fs::File::create(dir.join("memory.cow")).unwrap();
        f.write_all(bytes).unwrap();
    }

    #[test]
    fn sign_then_verify_round_trips() {
        let dir = tmp_dir("roundtrip");
        write_memory_cow(&dir, b"hello world");
        let mut m = Manifest::new(1, 11, 4096, 1);
        let key = vec![0xA5u8; 32];
        sign_manifest(&mut m, &dir, &key).unwrap();
        assert!(m.signature.is_some());
        assert_eq!(m.memory_cow_sha256.as_deref().unwrap().len(), 64);
        verify_manifest(&m, &dir, &key).expect("round-trip verify");
    }

    #[test]
    fn verify_rejects_tampered_memory_cow() {
        let dir = tmp_dir("tampered-cow");
        write_memory_cow(&dir, b"hello world");
        let mut m = Manifest::new(1, 11, 4096, 1);
        let key = vec![0x5Au8; 32];
        sign_manifest(&mut m, &dir, &key).unwrap();
        write_memory_cow(&dir, b"HELLO WORLD");
        let err = verify_manifest(&m, &dir, &key).unwrap_err();
        assert!(matches!(err, SnapshotError::SignatureMismatch { .. }));
    }

    #[test]
    fn verify_rejects_tampered_manifest_field() {
        let dir = tmp_dir("tampered-manifest");
        write_memory_cow(&dir, b"payload");
        let mut m = Manifest::new(1, 7, 4096, 1);
        let key = vec![0x33u8; 32];
        sign_manifest(&mut m, &dir, &key).unwrap();
        m.labels.insert("tampered".into(), "yes".into());
        let err = verify_manifest(&m, &dir, &key).unwrap_err();
        assert!(matches!(err, SnapshotError::SignatureMismatch { .. }));
    }

    #[test]
    fn verify_rejects_wrong_key() {
        let dir = tmp_dir("wrong-key");
        write_memory_cow(&dir, b"abc");
        let mut m = Manifest::new(1, 3, 4096, 1);
        let signing = vec![0x11u8; 32];
        sign_manifest(&mut m, &dir, &signing).unwrap();
        let verifying = vec![0x22u8; 32];
        let err = verify_manifest(&m, &dir, &verifying).unwrap_err();
        assert!(matches!(err, SnapshotError::SignatureMismatch { .. }));
    }

    #[test]
    fn verify_rejects_missing_signature() {
        let dir = tmp_dir("missing-sig");
        write_memory_cow(&dir, b"abc");
        let m = Manifest::new(1, 3, 4096, 1);
        let err = verify_manifest(&m, &dir, &[0u8; 32]).unwrap_err();
        assert!(matches!(err, SnapshotError::MissingSignature));
    }

    #[test]
    fn verify_rejects_path_traversal_backing_file() {
        let dir = tmp_dir("traversal");
        write_memory_cow(&dir, b"abc");
        let mut m = Manifest::new(1, 3, 4096, 1);
        let key = vec![0x77u8; 32];
        sign_manifest(&mut m, &dir, &key).unwrap();
        // An attacker mutates the manifest after signing to point at
        // a file outside the snapshot dir. Verify must refuse.
        m.backing_file = "../etc/passwd".into();
        let err = verify_manifest(&m, &dir, &key).unwrap_err();
        assert!(
            matches!(err, SnapshotError::Signing { ref reason } if reason.contains("backing_file")),
            "got {err:?}"
        );
    }

    #[test]
    fn verify_rejects_absolute_backing_file() {
        let dir = tmp_dir("abs");
        write_memory_cow(&dir, b"abc");
        let mut m = Manifest::new(1, 3, 4096, 1);
        let key = vec![0x33u8; 32];
        sign_manifest(&mut m, &dir, &key).unwrap();
        m.backing_file = "/etc/passwd".into();
        let err = verify_manifest(&m, &dir, &key).unwrap_err();
        assert!(matches!(err, SnapshotError::Signing { .. }), "got {err:?}");
    }

    #[test]
    fn sign_rejects_path_traversal_backing_file() {
        let dir = tmp_dir("sign-traversal");
        write_memory_cow(&dir, b"abc");
        let mut m = Manifest::new(1, 3, 4096, 1);
        m.backing_file = "../memory.cow".into();
        let err = sign_manifest(&mut m, &dir, &[0u8; 32]).unwrap_err();
        assert!(matches!(err, SnapshotError::Signing { .. }), "got {err:?}");
        assert!(
            m.signature.is_none(),
            "sign_manifest left a partial signature"
        );
    }

    // env tests touch a process-global env var: serialize them against
    // each other with a Mutex to avoid races under `cargo test`'s
    // thread pool.
    fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        LOCK.get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[cfg(unix)]
    #[test]
    fn invalid_encoding_never_disables_signing_or_echoes_key_material() {
        use std::os::unix::ffi::OsStrExt;
        let _guard = env_lock();
        let before = env::var_os(SIGNING_KEY_ENV);
        env::set_var(
            SIGNING_KEY_ENV,
            std::ffi::OsStr::from_bytes(b"private-value-\xff"),
        );
        let result = env_key();
        match before {
            Some(v) => env::set_var(SIGNING_KEY_ENV, v),
            None => env::remove_var(SIGNING_KEY_ENV),
        }
        assert!(matches!(result, Err(SnapshotError::Signing { reason })
            if reason.contains(SIGNING_KEY_ENV) && !reason.contains("private-value")));
    }

    #[test]
    fn env_key_rejects_short_key() {
        let _guard = env_lock();
        let before = env::var_os(SIGNING_KEY_ENV);
        env::set_var(SIGNING_KEY_ENV, B64.encode([0u8; 16]));
        let err = env_key().unwrap_err();
        assert!(matches!(err, SnapshotError::Signing { .. }));
        match before {
            Some(v) => env::set_var(SIGNING_KEY_ENV, v),
            None => env::remove_var(SIGNING_KEY_ENV),
        }
    }

    #[test]
    fn env_key_parses_valid_key() {
        let _guard = env_lock();
        let before = env::var_os(SIGNING_KEY_ENV);
        env::set_var(SIGNING_KEY_ENV, B64.encode([7u8; 32]));
        let key = env_key().unwrap().unwrap();
        assert_eq!(key, vec![7u8; 32]);
        match before {
            Some(v) => env::set_var(SIGNING_KEY_ENV, v),
            None => env::remove_var(SIGNING_KEY_ENV),
        }
    }
}
