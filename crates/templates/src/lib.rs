//! Named sandbox templates.
//!
//! A **template** is a named, immutable pointer to a bootable image
//! set — `(kernel, rootfs, cmdline, defaults)` plus an optional
//! `base_snapshot_id` for warm templates — with public-or-org
//! tenancy. The control plane loads the registry at startup from a
//! JSON file named by `NANOVM_TEMPLATES_PATH`, exposes it through
//! `GET /v1/templates`, and resolves `CreateVmRequest.template` to
//! concrete `kernel` / `rootfs` / `cmdline` before dispatch.
//!
//! This crate is deliberately free of `axum`, `tokio`, and `vm-core`
//! so it can be unit-tested on any host and reused from the CLI
//! without pulling in the control-plane crate.
//!
//! See `/mnt/project-files/templates/design.md` for the full design.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Current registry file format version. A loader refuses a file
/// whose `version` it does not know, so old binaries don't silently
/// ignore a new field.
pub const REGISTRY_FORMAT_VERSION: u32 = 2;

/// How to present the verified root filesystem to the guest.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RootfsKind {
    /// Existing virtio block image.
    #[default]
    Block,
    /// Linux early userspace archive loaded with the kernel.
    Initramfs,
    /// Verified archive whose guest must acknowledge each fork. Kept as
    /// an enum variant so older readers reject the template instead of
    /// silently ignoring a new optional hook flag.
    #[serde(rename = "initramfs+fork-hook")]
    HookedInitramfs,
}

impl RootfsKind {
    /// Both archive variants require a verified kernel and initrd.
    fn is_initramfs(self) -> bool {
        matches!(self, Self::Initramfs | Self::HookedInitramfs)
    }
}

/// Who can see a template.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TemplateVisibility {
    /// Any authenticated caller can list and launch it.
    Public,
    /// Only callers whose org id equals `owner_org` can see it.
    Org,
}

/// One template entry.
///
/// Once a template is in the registry, its fields are immutable. A
/// new version is a new `name` (`python-3.12`, `python-3.13`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Template {
    /// Stable id, `[a-z0-9][a-z0-9-]{0,62}`.
    pub name: String,
    /// One-line description surfaced to callers.
    #[serde(default)]
    pub description: String,
    /// Who can see this template.
    pub visibility: TemplateVisibility,
    /// Org id this template is scoped to. Required when
    /// `visibility == Org`; must be absent when `visibility == Public`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_org: Option<String>,
    /// On-host path to the kernel image.
    pub kernel: PathBuf,
    /// Optional SHA-256 of the kernel file, lowercase hex. When set,
    /// the loader verifies the file matches on load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel_sha256: Option<String>,
    /// On-host path to the rootfs image.
    pub rootfs: PathBuf,
    /// Version 1 registries always use block devices.
    #[serde(default)]
    pub rootfs_kind: RootfsKind,
    /// Optional SHA-256 of the rootfs file, lowercase hex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rootfs_sha256: Option<String>,
    /// Kernel cmdline. Empty string allowed but unusual.
    #[serde(default)]
    pub cmdline: String,
    /// Default vCPU count applied when `CreateVmRequest` left it at
    /// its own default. The request's explicit value always wins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_vcpus: Option<u32>,
    /// Default memory (MiB) applied when `CreateVmRequest` left it at
    /// its own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_memory_mib: Option<u64>,
    /// Optional warm base snapshot id (see "warm templates" in the
    /// design doc). When set, `create_vm` forks from this snapshot
    /// instead of cold-booting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_snapshot_id: Option<u64>,
    /// Free-form string labels surfaced in the listing.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
}

/// On-disk registry wrapper. The loader parses this; callers consume
/// [`TemplateRegistry`] instead.
#[derive(Debug, Clone, Deserialize, Serialize)]
struct RegistryFile {
    version: u32,
    #[serde(default)]
    templates: Vec<Template>,
}

/// In-memory registry. Cheap to clone; held inside an `Arc` by the
/// control-plane `AppState`.
#[derive(Debug, Clone, Default)]
pub struct TemplateRegistry {
    by_name: BTreeMap<String, Template>,
}

/// Errors produced by registry loading / resolution.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum TemplateError {
    /// Filesystem I/O failure reading the registry file or an image.
    #[error("template registry io: {0}")]
    Io(#[from] std::io::Error),
    /// JSON parse failure.
    #[error("template registry parse: {0}")]
    Parse(#[from] serde_json::Error),
    /// Registry file's `version` is not known to this binary.
    #[error("unsupported template registry format_version {found}, expected {expected}")]
    UnsupportedVersion {
        /// The value we found in the file.
        found: u32,
        /// The version this binary accepts.
        expected: u32,
    },
    /// Earlier servers would attach this archive as a block disk.
    #[error("initramfs templates require registry version 2")]
    InitramfsVersion,
    /// Two templates declared the same `name`.
    #[error("duplicate template name: {0}")]
    DuplicateName(String),
    /// Template name is not `[a-z0-9][a-z0-9-]{0,62}`.
    #[error("invalid template name: {0}")]
    InvalidName(String),
    /// `visibility=org` without `owner_org`, or `visibility=public`
    /// with one.
    #[error("template {name}: {msg}")]
    BadVisibility {
        /// Offending template name.
        name: String,
        /// Human-readable detail.
        msg: String,
    },
    /// Declared image sha256 did not match the file's bytes. The
    /// detail says which image and which hash.
    #[error("template {name}: {which} sha256 mismatch (expected {expected}, got {actual})")]
    HashMismatch {
        /// Offending template name.
        name: String,
        /// `"kernel"` or `"rootfs"`.
        which: &'static str,
        /// Hex of the hash in the registry.
        expected: String,
        /// Hex of the hash we computed.
        actual: String,
    },
    /// `NANOVM_TEMPLATE_IMAGE_VERIFY=1` was set but a template was
    /// missing one of the hashes.
    #[error("template {name}: {which}_sha256 required by strict mode but not set")]
    HashRequired {
        /// Offending template name.
        name: String,
        /// `"kernel"` or `"rootfs"`.
        which: &'static str,
    },
}

/// How to behave when a template declares a hash but the image file
/// is missing.
///
/// Prod deployments use `Strict`: a declared hash must match a
/// present file at load time, else refuse to start. A developer
/// loading a registry with hashes before the images have been
/// synced uses `BestEffort`: a missing file is skipped and the
/// template is loaded without a hash check. `Strict` is the
/// default used by the control-plane startup path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashPolicy {
    /// All declared hashes must verify against an on-disk file.
    Strict,
    /// If the file does not exist, skip the hash check and load the
    /// template. If the file exists and the hash does not match, that
    /// is still an error.
    BestEffort,
}

/// How to behave when a template does **not** declare a hash.
///
/// `RequireHashes = true` is for prod: a template without a declared
/// `kernel_sha256` or `rootfs_sha256` is rejected. Source of this
/// value is the env var `NANOVM_TEMPLATE_IMAGE_VERIFY=1`.
#[derive(Debug, Clone, Copy, Default)]
pub struct LoadOptions {
    /// Policy for existing declared hashes.
    pub hash_policy: Option<HashPolicy>,
    /// If true, every template must declare both a kernel and a
    /// rootfs hash. Disabled by default.
    pub require_hashes: bool,
}

impl TemplateRegistry {
    /// Build a registry from an in-memory list of templates. Validates
    /// names, visibility, uniqueness. Does **not** read image files.
    pub fn from_templates(templates: Vec<Template>) -> Result<Self, TemplateError> {
        let mut by_name = BTreeMap::new();
        for t in templates {
            validate_name(&t.name)?;
            validate_visibility(&t)?;
            if by_name.insert(t.name.clone(), t.clone()).is_some() {
                return Err(TemplateError::DuplicateName(t.name));
            }
        }
        Ok(Self { by_name })
    }

    /// Parse a registry file's bytes, with no image verification.
    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, TemplateError> {
        let file: RegistryFile = serde_json::from_slice(bytes)?;
        if !matches!(file.version, 1 | REGISTRY_FORMAT_VERSION) {
            return Err(TemplateError::UnsupportedVersion {
                found: file.version,
                expected: REGISTRY_FORMAT_VERSION,
            });
        }
        if file.version == 1 && file.templates.iter().any(|t| t.rootfs_kind.is_initramfs()) {
            return Err(TemplateError::InitramfsVersion);
        }
        Self::from_templates(file.templates)
    }

    /// Load a registry from a JSON file on disk, verifying image
    /// hashes per `opts`.
    pub fn load_from_file(
        path: impl AsRef<Path>,
        opts: LoadOptions,
    ) -> Result<Self, TemplateError> {
        let bytes = fs::read(path.as_ref())?;
        let reg = Self::from_json_bytes(&bytes)?;
        reg.verify_images(opts)?;
        Ok(reg)
    }

    /// Hash every image a template declares and compare to the
    /// template's declared hash. See [`LoadOptions`] for the policy.
    pub fn verify_images(&self, opts: LoadOptions) -> Result<(), TemplateError> {
        for t in self.by_name.values() {
            let opts = if t.rootfs_kind.is_initramfs() {
                LoadOptions {
                    require_hashes: true,
                    hash_policy: Some(HashPolicy::Strict),
                }
            } else {
                opts
            };
            let policy = opts.hash_policy.unwrap_or(HashPolicy::Strict);
            check_one_hash(
                t,
                "kernel",
                &t.kernel,
                t.kernel_sha256.as_deref(),
                opts,
                policy,
            )?;
            check_one_hash(
                t,
                "rootfs",
                &t.rootfs,
                t.rootfs_sha256.as_deref(),
                opts,
                policy,
            )?;
        }
        Ok(())
    }

    /// Look up a template by name without any visibility filtering.
    /// Prefer [`Self::get_for`] on the request path — `lookup` is for
    /// admin tooling and tests.
    pub fn lookup(&self, name: &str) -> Option<&Template> {
        self.by_name.get(name)
    }

    /// Look up a template by name, applying tenancy. Returns `None`
    /// both when the template does not exist and when the caller's
    /// `caller_org` cannot see it — the handler surfaces either as a
    /// 404, never a 403.
    pub fn get_for(&self, name: &str, caller_org: Option<&str>) -> Option<&Template> {
        let t = self.by_name.get(name)?;
        if visible_to(t, caller_org) {
            Some(t)
        } else {
            None
        }
    }

    /// List templates the caller can see. Public templates always
    /// appear; `org` templates appear when `caller_org` matches.
    /// Deterministic order (by name).
    pub fn list_for(&self, caller_org: Option<&str>) -> Vec<&Template> {
        self.by_name
            .values()
            .filter(|t| visible_to(t, caller_org))
            .collect()
    }

    /// Count of templates in the registry. Useful for startup logs.
    pub fn len(&self) -> usize {
        self.by_name.len()
    }

    /// True iff empty.
    pub fn is_empty(&self) -> bool {
        self.by_name.is_empty()
    }
}

fn visible_to(t: &Template, caller_org: Option<&str>) -> bool {
    match t.visibility {
        TemplateVisibility::Public => true,
        TemplateVisibility::Org => match (t.owner_org.as_deref(), caller_org) {
            (Some(o), Some(c)) => o == c,
            _ => false,
        },
    }
}

fn validate_name(name: &str) -> Result<(), TemplateError> {
    // `[a-z0-9][a-z0-9-]{0,62}` — length 1..=63.
    if name.is_empty() || name.len() > 63 {
        return Err(TemplateError::InvalidName(name.to_owned()));
    }
    let mut bytes = name.bytes();
    let first = bytes.next().unwrap();
    let ok_first = first.is_ascii_lowercase() || first.is_ascii_digit();
    let ok_rest = bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !(ok_first && ok_rest) {
        return Err(TemplateError::InvalidName(name.to_owned()));
    }
    Ok(())
}

fn validate_visibility(t: &Template) -> Result<(), TemplateError> {
    match (t.visibility, t.owner_org.as_deref()) {
        (TemplateVisibility::Public, None) => Ok(()),
        (TemplateVisibility::Public, Some(_)) => Err(TemplateError::BadVisibility {
            name: t.name.clone(),
            msg: "owner_org must be absent when visibility=public".into(),
        }),
        (TemplateVisibility::Org, Some(_)) => Ok(()),
        (TemplateVisibility::Org, None) => Err(TemplateError::BadVisibility {
            name: t.name.clone(),
            msg: "owner_org required when visibility=org".into(),
        }),
    }
}

fn check_one_hash(
    t: &Template,
    which: &'static str,
    path: &Path,
    declared: Option<&str>,
    opts: LoadOptions,
    policy: HashPolicy,
) -> Result<(), TemplateError> {
    let declared = match declared {
        Some(h) => h,
        None => {
            if opts.require_hashes {
                return Err(TemplateError::HashRequired {
                    name: t.name.clone(),
                    which,
                });
            }
            return Ok(());
        }
    };
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                && matches!(policy, HashPolicy::BestEffort) =>
        {
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    };
    let actual = sha256_hex(file)?;
    if !ct_eq_lower(&actual, declared) {
        return Err(TemplateError::HashMismatch {
            name: t.name.clone(),
            which,
            expected: declared.to_owned(),
            actual,
        });
    }
    Ok(())
}

fn sha256_hex(mut r: impl Read) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest.as_slice() {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

fn ct_eq_lower(a: &str, b: &str) -> bool {
    // Hashes are short and non-secret; constant time isn't required
    // here (the HMAC in snapshot::signing is where it matters), but a
    // tiny helper keeps the comparison case-insensitive on `b` so a
    // hand-pasted uppercase hash still matches.
    if a.len() != b.len() {
        return false;
    }
    a.bytes()
        .zip(b.bytes())
        .all(|(x, y)| x == y.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn initramfs_requires_v2_and_verified_images() {
        let legacy = br#"{"version":1,"templates":[{"name":"old","visibility":"public","kernel":"k","rootfs":"disk"}]}"#;
        assert_eq!(
            TemplateRegistry::from_json_bytes(legacy)
                .unwrap()
                .lookup("old")
                .unwrap()
                .rootfs_kind,
            RootfsKind::Block
        );
        let mut t = pub_tpl("archive", "k", "archive");
        t.rootfs_kind = RootfsKind::Initramfs;
        let mut file = RegistryFile {
            version: 1,
            templates: vec![t],
        };
        assert!(matches!(
            TemplateRegistry::from_json_bytes(&serde_json::to_vec(&file).unwrap()),
            Err(TemplateError::InitramfsVersion)
        ));
        file.version = 2;
        let reg = TemplateRegistry::from_json_bytes(&serde_json::to_vec(&file).unwrap()).unwrap();
        assert!(matches!(
            reg.verify_images(LoadOptions::default()),
            Err(TemplateError::HashRequired {
                which: "kernel",
                ..
            })
        ));
    }

    #[test]
    fn hooked_archive_requires_v2_and_hashes_even_under_permissive_policy() {
        let mut t = pub_tpl("petclinic", "k", "archive");
        t.rootfs_kind = RootfsKind::HookedInitramfs;
        let mut file = RegistryFile {
            version: 1,
            templates: vec![t],
        };
        assert!(matches!(
            TemplateRegistry::from_json_bytes(&serde_json::to_vec(&file).unwrap()),
            Err(TemplateError::InitramfsVersion)
        ));
        file.version = 2;
        let json = serde_json::to_string(&file).unwrap();
        assert!(json.contains("initramfs+fork-hook"));
        let registry = TemplateRegistry::from_json_bytes(json.as_bytes()).unwrap();
        assert!(matches!(
            registry.verify_images(LoadOptions::default()),
            Err(TemplateError::HashRequired {
                which: "kernel",
                ..
            })
        ));
        assert!(TemplateRegistry::from_json_bytes(
            json.replace("initramfs+fork-hook", "initramfs+typo")
                .as_bytes()
        )
        .is_err());
    }

    fn pub_tpl(name: &str, kernel: &str, rootfs: &str) -> Template {
        Template {
            name: name.into(),
            description: String::new(),
            visibility: TemplateVisibility::Public,
            owner_org: None,
            kernel: PathBuf::from(kernel),
            kernel_sha256: None,
            rootfs: PathBuf::from(rootfs),
            rootfs_kind: RootfsKind::Block,
            rootfs_sha256: None,
            cmdline: String::new(),
            default_vcpus: None,
            default_memory_mib: None,
            base_snapshot_id: None,
            labels: BTreeMap::new(),
        }
    }

    #[test]
    fn name_rules() {
        assert!(validate_name("a").is_ok());
        assert!(validate_name("python-3-12").is_ok());
        assert!(validate_name("0name").is_ok());
        assert!(validate_name("").is_err());
        assert!(validate_name("Python").is_err());
        assert!(validate_name("-leading").is_err());
        assert!(validate_name("under_score").is_err());
        assert!(validate_name(&"x".repeat(64)).is_err());
    }

    #[test]
    fn visibility_requires_owner_org() {
        let mut org = pub_tpl("t", "/k", "/r");
        org.visibility = TemplateVisibility::Org;
        assert!(TemplateRegistry::from_templates(vec![org.clone()]).is_err());
        org.owner_org = Some("orgA".into());
        assert!(TemplateRegistry::from_templates(vec![org]).is_ok());
    }

    #[test]
    fn public_rejects_owner_org() {
        let mut t = pub_tpl("t", "/k", "/r");
        t.owner_org = Some("orgA".into());
        assert!(TemplateRegistry::from_templates(vec![t]).is_err());
    }

    #[test]
    fn duplicate_names_rejected() {
        let a = pub_tpl("same", "/k", "/r");
        let b = pub_tpl("same", "/k2", "/r2");
        assert!(matches!(
            TemplateRegistry::from_templates(vec![a, b]),
            Err(TemplateError::DuplicateName(_))
        ));
    }

    #[test]
    fn tenancy_filters() {
        let pub_t = pub_tpl("pub", "/k", "/r");
        let org_t = Template {
            visibility: TemplateVisibility::Org,
            owner_org: Some("orgA".into()),
            ..pub_tpl("org", "/k", "/r")
        };
        let reg = TemplateRegistry::from_templates(vec![pub_t, org_t]).unwrap();

        // Public visible to everyone.
        assert!(reg.get_for("pub", None).is_some());
        assert!(reg.get_for("pub", Some("orgB")).is_some());

        // Org only to its own org.
        assert!(reg.get_for("org", Some("orgA")).is_some());
        assert!(reg.get_for("org", Some("orgB")).is_none());
        assert!(reg.get_for("org", None).is_none());

        // Listing.
        let for_a: Vec<_> = reg
            .list_for(Some("orgA"))
            .iter()
            .map(|t| t.name.clone())
            .collect();
        assert_eq!(for_a, vec!["org", "pub"]);
        let for_b: Vec<_> = reg
            .list_for(Some("orgB"))
            .iter()
            .map(|t| t.name.clone())
            .collect();
        assert_eq!(for_b, vec!["pub"]);
        let for_anon: Vec<_> = reg.list_for(None).iter().map(|t| t.name.clone()).collect();
        assert_eq!(for_anon, vec!["pub"]);
    }

    #[test]
    fn json_round_trip() {
        let t = pub_tpl("python-3-12", "/img/vmlinux", "/img/py.ext4");
        let reg = TemplateRegistry::from_templates(vec![t]).unwrap();
        let file = RegistryFile {
            version: REGISTRY_FORMAT_VERSION,
            templates: reg.by_name.values().cloned().collect(),
        };
        let bytes = serde_json::to_vec(&file).unwrap();
        let round = TemplateRegistry::from_json_bytes(&bytes).unwrap();
        assert_eq!(
            round.lookup("python-3-12").unwrap().rootfs,
            PathBuf::from("/img/py.ext4")
        );
    }

    #[test]
    fn rejects_unknown_version() {
        let json = br#"{"version": 99, "templates": []}"#;
        assert!(matches!(
            TemplateRegistry::from_json_bytes(json),
            Err(TemplateError::UnsupportedVersion { .. })
        ));
    }

    #[test]
    fn hash_mismatch_detected() {
        let dir = tempfile::tempdir().unwrap();
        let k = dir.path().join("vmlinux");
        let r = dir.path().join("rootfs.ext4");
        std::fs::File::create(&k)
            .unwrap()
            .write_all(b"kernel-bytes")
            .unwrap();
        std::fs::File::create(&r)
            .unwrap()
            .write_all(b"rootfs-bytes")
            .unwrap();

        let real_k = sha256_hex(&b"kernel-bytes"[..]).unwrap();
        let real_r = sha256_hex(&b"rootfs-bytes"[..]).unwrap();

        // Matching hashes verify.
        let good = Template {
            kernel: k.clone(),
            kernel_sha256: Some(real_k.clone()),
            rootfs: r.clone(),
            rootfs_sha256: Some(real_r.clone()),
            ..pub_tpl("good", "", "")
        };
        let reg = TemplateRegistry::from_templates(vec![good]).unwrap();
        reg.verify_images(LoadOptions::default()).unwrap();

        // A wrong rootfs hash is caught.
        let bad = Template {
            kernel: k.clone(),
            kernel_sha256: Some(real_k.clone()),
            rootfs: r.clone(),
            rootfs_sha256: Some("0".repeat(64)),
            ..pub_tpl("bad", "", "")
        };
        let reg = TemplateRegistry::from_templates(vec![bad]).unwrap();
        let err = reg.verify_images(LoadOptions::default()).unwrap_err();
        assert!(matches!(
            err,
            TemplateError::HashMismatch {
                which: "rootfs",
                ..
            }
        ));
    }

    #[test]
    fn best_effort_tolerates_missing_image() {
        let bad = Template {
            kernel: PathBuf::from("/does/not/exist/vmlinux"),
            kernel_sha256: Some("a".repeat(64)),
            rootfs: PathBuf::from("/does/not/exist/rootfs"),
            rootfs_sha256: Some("b".repeat(64)),
            ..pub_tpl("absent", "", "")
        };
        let reg = TemplateRegistry::from_templates(vec![bad]).unwrap();
        let opts = LoadOptions {
            hash_policy: Some(HashPolicy::BestEffort),
            require_hashes: false,
        };
        reg.verify_images(opts).unwrap();

        // Strict on the same registry fails loudly.
        assert!(reg.verify_images(LoadOptions::default()).is_err());
    }

    #[test]
    fn require_hashes_rejects_unhashed_template() {
        let unhashed = pub_tpl("naked", "/k", "/r");
        let reg = TemplateRegistry::from_templates(vec![unhashed]).unwrap();
        let strict = LoadOptions {
            hash_policy: Some(HashPolicy::BestEffort),
            require_hashes: true,
        };
        let err = reg.verify_images(strict).unwrap_err();
        assert!(matches!(
            err,
            TemplateError::HashRequired {
                which: "kernel",
                ..
            }
        ));
    }

    #[test]
    fn hex_is_case_insensitive_on_declared() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f");
        std::fs::File::create(&p)
            .unwrap()
            .write_all(b"abc")
            .unwrap();
        let hex_upper = sha256_hex(&b"abc"[..]).unwrap().to_ascii_uppercase();
        let t = Template {
            kernel: p.clone(),
            kernel_sha256: Some(hex_upper),
            rootfs: p,
            rootfs_sha256: Some(sha256_hex(&b"abc"[..]).unwrap()),
            ..pub_tpl("mix", "", "")
        };
        let reg = TemplateRegistry::from_templates(vec![t]).unwrap();
        reg.verify_images(LoadOptions::default()).unwrap();
    }
}
