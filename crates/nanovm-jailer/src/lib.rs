//! Per-VM cgroup v2 setup + `execve()`.
//!
//! The jailer is a small privileged shim that runs once per VM,
//! does the cgroup work the worker can't do for itself (because
//! the worker has already cleared the privileges needed to create
//! a sibling cgroup), then `execve()`s into `nanovm-vmm-child`.
//! From the kernel's point of view the resulting process is in
//! the new cgroup with the requested `memory.max` and `cpu.max`
//! applied — and *every subprocess the worker spawns* inherits
//! the same cap. A fork-bomb inside the mock backend, an OOM
//! allocator loop inside a real-KVM guest, a busy-spin vCPU
//! thread — they all trip the kernel's per-VM cap and the rest
//! of the host stays up.
//!
//! ## Design
//!
//! - **Single binary, no daemon.** The jailer is invoked once per
//!   VM, finishes its setup, and `exec()`s into the worker. There's
//!   nothing to keep running.
//! - **Caller picks the parent cgroup.** Defaults to whatever
//!   cgroup we landed in (`/proc/self/cgroup`), so under systemd
//!   `Delegate=yes` the parent is the service's own slice; under a
//!   user session it's the user slice. Override with
//!   `--cgroup-parent` when the operator is doing something fancier
//!   (e.g. carving out a `nanovm.slice/tenant-a` per-tenant slice).
//! - **Fail loud on misconfig.** A garbage env var, a missing
//!   controller delegation, a leftover cgroup from a crashed
//!   predecessor — every one of these is an actionable diagnostic.
//!   We don't silently drop a cap.
//! - **No unsafe code.** `std::os::unix::process::CommandExt::exec`
//!   is safe Rust; we call it through `Command::exec`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::convert::Infallible;
use std::fs;
use std::path::{Path, PathBuf};

/// Default cpu.max period in microseconds. 100 ms is the kernel
/// default and what systemd uses; keeping it matches operator
/// expectations and avoids surprising p99 jitter from a shorter
/// window.
const CPU_PERIOD_US: u64 = 100_000;

/// Root of the cgroup v2 unified hierarchy on every modern distro.
const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// Per-VM jailer configuration. Constructed from CLI args in
/// `main.rs`; exposed as a struct so the unit tests can build it
/// without going through `clap`.
#[derive(Debug, Clone)]
pub struct JailerConfig {
    /// Numeric VM id. Used to name the per-VM cgroup directory
    /// (`nanovm-vm-<id>`) so siblings are clearly distinguishable
    /// in the cgroupfs.
    pub vm_id: u64,
    /// Memory cap in MiB. `None` skips the memory.max write.
    pub memory_limit_mib: Option<u64>,
    /// CPU quota in percent-of-one-CPU. `None` skips the
    /// cpu.max write. 100 → exactly one CPU; 200 → two CPUs.
    pub cpu_quota_pct: Option<u32>,
    /// Path the worker will bind to. We pass it through as
    /// `--socket` on the exec.
    pub socket: PathBuf,
    /// Absolute path to the `nanovm-vmm-child` binary the jailer
    /// will `exec()` into. We don't search `$PATH`: explicit is
    /// safer for a privileged helper.
    pub vmm_child_binary: PathBuf,
    /// Optional override for the parent cgroup directory. When
    /// `None`, the jailer uses its own cgroup as the parent.
    pub cgroup_parent: Option<PathBuf>,
    /// Numeric UID to drop to before `execve()`. `None` keeps the
    /// jailer's own UID (typically the operator service user).
    /// When set, the kernel performs `setuid()` in this process
    /// just before `execve` — anything the worker does afterwards
    /// runs as that UID. See G2 in `docs/threat-model.md`: running
    /// each `nanovm-vmm-child` under a per-VM UID keeps a VMM
    /// compromise from reading sibling VMMs' snapshot files and
    /// sockets.
    ///
    /// Optional per-VM rootfs. When set, the jailer calls
    /// `chroot(2)` into this directory before `execve`, so the
    /// worker sees it as `/`. Must be an absolute path. The
    /// jailer must still have `CAP_SYS_CHROOT` at the chroot
    /// call, which is why it runs before the UID drop.
    ///
    /// After chroot, the kernel resolves every path relative to
    /// this directory. The operator is responsible for staging it
    /// so that the worker can find everything it needs:
    ///
    /// - `vmm_child_binary` at its exact absolute path (the
    ///   `execve` target).
    /// - Dynamic linker + shared libraries `nanovm-vmm-child` is
    ///   linked against (`/lib64/ld-linux-*`, `/lib`, `/usr/lib`),
    ///   unless the worker is a static build.
    /// - `socket`'s parent directory so the worker can bind to it.
    /// - `/dev/kvm` — bind-mount it in (`mount --bind /dev/kvm
    ///   <chroot_dir>/dev/kvm`) or create it with `mknod c 10 232`
    ///   so the worker can open it after the UID drop; make sure
    ///   permissions still let the `--run-as-gid` group read/write.
    /// - `/proc` and `/sys` if the worker reads either (the
    ///   current code reads neither, but the Rust runtime may).
    ///
    /// `cwd` is set to `/` (= the new root) after chroot so
    /// relative lookups stay inside the sandbox.
    ///
    /// Closes the second half of G2 in `docs/threat-model.md`.
    /// This is `chroot`, not `pivot_root`: it is weaker than a
    /// proper mount namespace, but combined with the UID drop
    /// (which strips `CAP_SYS_CHROOT` from the worker) it closes
    /// the "worker can read sibling snapshot files by path" half
    /// of G2. Mount-namespace isolation (`CLONE_NEWNS` +
    /// `pivot_root`) remains a separate follow-up.
    pub chroot_dir: Option<PathBuf>,
    /// When the jailer runs as root and `run_as_uid` is set
    /// without an explicit group list, Rust's stdlib clears
    /// supplementary groups via `setgroups(0, NULL)` before the
    /// `setuid` — so the per-VM worker loses the operator's
    /// supplementary groups, which is what G2 wants. (If the
    /// jailer lacks CAP_SETGID the stdlib swallows `EPERM`;
    /// operators who need the guarantee should also run under
    /// `setpriv --clear-groups`.)
    ///
    /// Consequence: the worker loses membership in the `kvm`
    /// group too. If it opens `/dev/kvm` after the drop, pair
    /// this with `run_as_gid = Some(<kvm_gid>)` so the primary
    /// GID retains access, or relax the device permissions.
    pub run_as_uid: Option<u32>,
    /// Numeric GID to drop to before `execve()`. `None` keeps the
    /// jailer's own GID. Rust's stdlib always applies `setgid`
    /// before `setuid`, regardless of the order these fields are
    /// populated.
    pub run_as_gid: Option<u32>,
    /// If `Some`, forwarded to `nanovm-vmm-child` as `--expected-peer-uid`.
    /// The worker then enforces SO_PEERCRED against this value before
    /// processing any frames. `None` disables peer-UID enforcement in
    /// the worker. Closes G11 from `docs/threat-model.md`.
    pub expected_peer_uid: Option<u32>,
}

/// Errors the jailer can produce. Distinct from
/// `vm_core::VmError`: jailer failures happen before any VM
/// exists, so the orchestrator handles them as
/// process-spawn-failed rather than VM-side errors.
#[derive(Debug, thiserror::Error)]
pub enum JailerError {
    /// `chroot(2)` into the per-VM rootfs failed. Usually means
    /// the jailer lacks `CAP_SYS_CHROOT`, the directory doesn't
    /// exist, or the path crosses a mount that forbids chroot.
    #[error("chroot into {path}: {source}")]
    Chroot {
        /// The directory we tried to chroot into.
        path: PathBuf,
        /// The underlying OS error.
        #[source]
        source: std::io::Error,
    },
    /// Reading or writing a cgroup file failed.
    #[error("cgroup I/O at {path}: {source}")]
    Io {
        /// The file we were trying to read or write.
        path: PathBuf,
        /// The underlying OS error.
        #[source]
        source: std::io::Error,
    },
    /// `/proc/self/cgroup` either didn't exist or didn't contain a
    /// cgroup v2 line. Indicates a legacy cgroup v1 host or a
    /// hybrid that hides v2 from the unified-hierarchy view.
    #[error("no cgroup v2 line in /proc/self/cgroup (legacy cgroup v1 host?)")]
    NoCgroupV2,
    /// Requested controllers aren't in the parent's
    /// `cgroup.subtree_control`. The most common cause is running
    /// outside a systemd `Delegate=` service.
    #[error(
        "parent cgroup {parent} does not delegate controllers {missing:?} \
         (enable them in {parent}/cgroup.subtree_control, or run under a \
         systemd unit with `Delegate=memory cpu`)"
    )]
    ControllersMissing {
        /// Path of the parent cgroup that's missing delegations.
        parent: PathBuf,
        /// Which controllers were missing.
        missing: Vec<String>,
    },
    /// The child cgroup directory already exists. A crashed
    /// predecessor with the same VM id left it behind, or the
    /// orchestrator double-spawned. Either way, we won't clobber.
    #[error("child cgroup {path} already exists (rmdir + retry)")]
    AlreadyExists {
        /// The conflicting directory.
        path: PathBuf,
    },
    /// `Command::exec()` returned (it shouldn't if the exec
    /// succeeded; on Unix it only returns on failure).
    #[error("exec into {binary}: {source}")]
    Exec {
        /// The binary we tried to exec into.
        binary: PathBuf,
        /// The OS error from execve(2).
        #[source]
        source: std::io::Error,
    },
}

/// Read `/proc/self/cgroup` and return the v2 path
/// (everything after the `0::` prefix). Pure: just file I/O +
/// string parsing.
pub fn own_cgroup_path() -> Result<String, JailerError> {
    let path = PathBuf::from("/proc/self/cgroup");
    let txt = fs::read_to_string(&path).map_err(|source| JailerError::Io { path, source })?;
    parse_own_cgroup_line(&txt)
}

/// Pure parser used by [`own_cgroup_path`] and the tests.
fn parse_own_cgroup_line(proc_self_cgroup: &str) -> Result<String, JailerError> {
    for line in proc_self_cgroup.lines() {
        if let Some(rest) = line.strip_prefix("0::") {
            return Ok(rest.to_owned());
        }
    }
    Err(JailerError::NoCgroupV2)
}

/// Compute the child cgroup directory we'll create for this VM.
/// Returns `<absolute parent>/nanovm-vm-<vm_id>`. Accepts either:
///
/// - an absolute cgroupfs path (`/sys/fs/cgroup/<own>`) — used verbatim
/// - a cgroup-relative path (`/user.slice/foo`) — joined under [`CGROUP_ROOT`]
///
/// Detecting "already absolute under CGROUP_ROOT" rather than blindly
/// re-prefixing avoids the `/sys/fs/cgroup/sys/fs/cgroup/...` double-
/// prefix bug a naive `push(trimmed)` would produce when the caller
/// has already absolutized the parent (which `apply_isolation_and_exec`
/// does).
pub fn child_cgroup_path(parent: &Path, vm_id: u64) -> PathBuf {
    let base = normalize_parent(parent);
    base.join(format!("nanovm-vm-{vm_id}"))
}

/// Walk back up every trailing `INIT_LEAF` segment in `p`.
/// The `/proc/self/cgroup` result may legitimately end in
/// `.../nanovm-jailer-init` when a long-lived parent called
/// `prepare_delegated_cgroup` earlier; it may even end in
/// `.../nanovm-jailer-init/nanovm-jailer-init` if a buggy restart
/// re-migrated. Stripping every such segment gives the real
/// delegated parent — the cgroup the per-VM leaves should sit
/// beside, not inside. If `p` is a single-segment path whose name
/// is `INIT_LEAF` (no parent), returns `p` unchanged.
pub fn strip_init_leaf_segments(p: &Path) -> PathBuf {
    let mut cur = p.to_path_buf();
    while cur.file_name().and_then(|n| n.to_str()) == Some(INIT_LEAF) {
        match cur.parent() {
            Some(parent) if parent != Path::new("") => cur = parent.to_path_buf(),
            _ => break,
        }
    }
    cur
}

/// Treat `parent` as an absolute cgroupfs path if it already lives
/// under [`CGROUP_ROOT`]; otherwise treat it as a cgroup-relative
/// path (the shape returned by `/proc/self/cgroup`) and join it
/// under the unified-hierarchy mount point. Returns the absolute
/// path either way.
fn normalize_parent(parent: &Path) -> PathBuf {
    let cgroup_root = Path::new(CGROUP_ROOT);
    if parent == cgroup_root || parent.starts_with(cgroup_root) {
        return parent.to_path_buf();
    }
    let parent_str = parent.to_string_lossy();
    let trimmed = parent_str.trim_start_matches('/');
    if trimmed.is_empty() {
        cgroup_root.to_path_buf()
    } else {
        cgroup_root.join(trimmed)
    }
}

/// Verify the parent has the listed controllers enabled in its
/// `cgroup.subtree_control`. Mirrors the
/// `vm-kvm::cgroups::check_controllers_delegated` shape.
pub fn check_controllers(parent: &Path, needed: &[&str]) -> Result<(), JailerError> {
    let path = parent.join("cgroup.subtree_control");
    let enabled = fs::read_to_string(&path).map_err(|source| JailerError::Io {
        path: path.clone(),
        source,
    })?;
    let tokens: Vec<&str> = enabled.split_ascii_whitespace().collect();
    let mut missing: Vec<String> = Vec::new();
    for &ctl in needed {
        if !tokens.contains(&ctl) {
            missing.push(ctl.to_owned());
        }
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(JailerError::ControllersMissing {
            parent: parent.to_path_buf(),
            missing,
        })
    }
}

/// Name of the "init" leaf cgroup we move the current process into
/// when we need to enable domain controllers in the delegated parent.
/// Under cgroup v2, a non-root cgroup can't have both direct
/// processes and a non-empty domain-controller `subtree_control`
/// (the kernel's "no internal processes" rule), so the long-lived
/// process that owns the delegation must migrate itself into a
/// dedicated sub-cgroup before enabling controllers.
///
/// The name is deliberately long and project-specific so the
/// walk-up heuristic in `apply_isolation_and_exec` can't collide
/// with an unrelated operator-chosen cgroup name.
pub const INIT_LEAF: &str = "nanovm-jailer-init";

/// Make `delegated` ready to host per-VM cgroups by enabling every
/// controller in `needed` in its `cgroup.subtree_control`.
///
/// Call this from the long-lived process that owns the delegated
/// cgroup (typically the control plane at startup, or the jailer
/// itself when running standalone). Design:
///
/// * **Idempotent.** If `cgroup.subtree_control` already has every
///   controller in `needed`, the call is a no-op and returns `Ok`.
/// * **Parallel-safe.** The function only moves the current process
///   into `delegated/_jailer-init` — never another process. Multiple
///   callers racing over the same delegated cgroup converge to the
///   same final state (each one moves only itself; the
///   `+<controller>` writes to `subtree_control` are idempotent).
/// * **Scope-respecting.** Only writes to `delegated/`'s own
///   `cgroup.subtree_control` and creates `delegated/_jailer-init`.
///   Does not touch anything above `delegated`.
/// * **Fail-closed.** If `delegated/cgroup.controllers` doesn't
///   expose a requested controller, or enabling still leaves it
///   missing from `subtree_control`, returns [`ControllersMissing`].
///
/// [`ControllersMissing`]: JailerError::ControllersMissing
pub fn prepare_delegated_cgroup(delegated: &Path, needed: &[&str]) -> Result<(), JailerError> {
    if needed.is_empty() {
        return Ok(());
    }

    // Fast path: already set up.
    if check_controllers(delegated, needed).is_ok() {
        return Ok(());
    }

    // Verify the host *could* delegate these controllers at all —
    // `cgroup.controllers` lists what's available at this cgroup.
    // If a controller isn't available, writing `+name` below would
    // return EOPNOTSUPP and we'd report a confusing error.
    let available_path = delegated.join("cgroup.controllers");
    let available = fs::read_to_string(&available_path).map_err(|source| JailerError::Io {
        path: available_path.clone(),
        source,
    })?;
    let available_tokens: Vec<&str> = available.split_ascii_whitespace().collect();
    let missing_from_available: Vec<String> = needed
        .iter()
        .filter(|c| !available_tokens.contains(c))
        .map(|c| (*c).to_owned())
        .collect();
    if !missing_from_available.is_empty() {
        return Err(JailerError::ControllersMissing {
            parent: delegated.to_path_buf(),
            missing: missing_from_available,
        });
    }

    // Migrate self into the init leaf so `delegated` has no direct
    // procs owned by us. If other processes (e.g. a sibling jailer
    // that hasn't migrated yet, or the operator's shell) are still
    // direct members of `delegated`, the subsequent subtree_control
    // write will fail with EBUSY and we surface a clear error.
    let init_leaf = delegated.join(INIT_LEAF);
    match fs::create_dir(&init_leaf) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(source) => {
            return Err(JailerError::Io {
                path: init_leaf,
                source,
            });
        }
    }
    let init_procs = init_leaf.join("cgroup.procs");
    let my_pid = std::process::id().to_string();
    fs::write(&init_procs, &my_pid).map_err(|source| JailerError::Io {
        path: init_procs,
        source,
    })?;

    // Enable each missing controller. Writes are idempotent — the
    // kernel ignores `+cpu` when cpu is already in subtree_control.
    // Under parallel callers, a sibling may still be a direct proc
    // of `delegated` the moment we write (it hasn't migrated into
    // the init leaf yet), in which case the kernel returns EBUSY.
    // Retry with a short backoff: the sibling's own migration
    // completes within milliseconds, and no caller holds a lock we
    // could wait on. 20 × 25 ms → give up after ~500 ms and surface
    // the Io error. In production the long-lived control plane
    // should have taken the fast path, so this loop only matters
    // for standalone / test configurations.
    let subtree_path = delegated.join("cgroup.subtree_control");
    let enabled_now = fs::read_to_string(&subtree_path).map_err(|source| JailerError::Io {
        path: subtree_path.clone(),
        source,
    })?;
    let enabled_tokens: Vec<&str> = enabled_now.split_ascii_whitespace().collect();
    for ctl in needed {
        if enabled_tokens.contains(ctl) {
            continue;
        }
        let token = format!("+{ctl}");
        let mut last_err: Option<std::io::Error> = None;
        for _ in 0..20u32 {
            match fs::write(&subtree_path, &token) {
                Ok(_) => {
                    last_err = None;
                    break;
                }
                Err(e) => {
                    last_err = Some(e);
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
            }
        }
        if let Some(source) = last_err {
            return Err(JailerError::Io {
                path: subtree_path.clone(),
                source,
            });
        }
    }

    // Verify the final state. If the kernel refused one of the
    // writes (e.g. direct procs remain in `delegated`, or the
    // controller is unavailable), the `+<name>` call above would
    // have returned EBUSY/EOPNOTSUPP already — but defend against
    // a silent partial enable.
    check_controllers(delegated, needed)
}

/// Determine which controllers we need delegated based on the
/// configured caps. `None` for both = empty list (caller can skip
/// the delegation check entirely, but still needs cgroup.procs).
pub fn required_controllers(cfg: &JailerConfig) -> Vec<&'static str> {
    let mut out = Vec::with_capacity(2);
    if cfg.memory_limit_mib.is_some() {
        out.push("memory");
    }
    if cfg.cpu_quota_pct.is_some() {
        out.push("cpu");
    }
    out
}

/// Apply the jailer's configuration to the current process and
/// then `execve()` into the worker binary. Returns `Infallible`
/// on success because the running program has been replaced; the
/// `Err` arm covers every pre-exec failure mode.
///
/// Order matters:
/// 1. Resolve the parent cgroup.
/// 2. Verify the parent delegates the needed controllers.
/// 3. `create_dir` the child cgroup (no `_all`: EEXIST is loud).
/// 4. Write `memory.max` and/or `cpu.max`.
/// 5. Move self into the child via `cgroup.procs`.
/// 6. `exec()` into the worker, passing `--socket` through.
///
/// Steps 4 and 5 are intentionally last because moving into a
/// cgroup before writing caps means the kernel briefly accounts
/// our jailer process against the new cgroup. That's harmless
/// (the jailer immediately execs), but the canonical Firecracker
/// order is "cap first, attach last," so we follow it.
pub fn apply_isolation_and_exec(cfg: JailerConfig) -> Result<Infallible, JailerError> {
    // Resolve the parent to an absolute cgroupfs path. Two paths:
    // - `--cgroup-parent /sys/fs/cgroup/foo` → used verbatim.
    // - `--cgroup-parent /user.slice/foo` (cgroup-relative, the shape
    //   `/proc/self/cgroup` returns) → joined under CGROUP_ROOT.
    // - `cgroup_parent` unset → resolve our own cgroup.
    let (parent, delegation_is_ours) = match &cfg.cgroup_parent {
        Some(p) => (normalize_parent(p), false),
        None => {
            // If a long-lived process (control plane, test driver,
            // or earlier jailer) has already set up delegation via
            // `prepare_delegated_cgroup`, our own cgroup is that
            // helper's init leaf — a sibling to where the per-VM
            // cgroups should land. Walk back up every `INIT_LEAF`
            // segment so the VM cgroup is created at the real
            // delegated parent, no matter how deeply a buggy
            // restart might have nested the leaves.
            let own = normalize_parent(Path::new(&own_cgroup_path()?));
            (strip_init_leaf_segments(&own), true)
        }
    };

    let needed = required_controllers(&cfg);
    if !needed.is_empty() {
        // When the parent is our own cgroup (the default), we own
        // the delegation and are responsible for self-migrating
        // into the init leaf so the kernel will let us enable
        // domain controllers. When the parent is operator-chosen
        // (`--cgroup-parent`), we trust the operator and only
        // verify — never touch their cgroup tree.
        if delegation_is_ours {
            prepare_delegated_cgroup(&parent, &needed)?;
        } else {
            check_controllers(&parent, &needed)?;
        }
    }

    let child = child_cgroup_path(&parent, cfg.vm_id);
    tracing::info!(
        vm_id = cfg.vm_id,
        cgroup = %child.display(),
        "creating per-VM cgroup"
    );
    fs::create_dir(&child).map_err(|source| match source.kind() {
        std::io::ErrorKind::AlreadyExists => JailerError::AlreadyExists {
            path: child.clone(),
        },
        _ => JailerError::Io {
            path: child.clone(),
            source,
        },
    })?;

    if let Some(mib) = cfg.memory_limit_mib {
        let bytes = mib.saturating_mul(1024 * 1024);
        let path = child.join("memory.max");
        fs::write(&path, bytes.to_string()).map_err(|source| JailerError::Io {
            path: path.clone(),
            source,
        })?;
        tracing::debug!(memory_max_bytes = bytes, "applied memory.max");

        // Pin swap to 0 so a memory-hungry guest hits OOM instead of
        // silently swapping past its cap — on a host with swap
        // enabled, `memory.max` alone lets a VM burn host I/O and
        // steal the oncall's quiet by offloading to disk. Best-effort
        // (ENOENT = kernel built without CONFIG_SWAP, which is fine).
        //
        // On an unexpected failure, rmdir the half-configured child
        // cgroup before returning — otherwise a retry with the same
        // `vm_id` trips `AlreadyExists` on the next spawn, which
        // looks like a crashed predecessor to an operator.
        let swap_path = child.join("memory.swap.max");
        match fs::write(&swap_path, "0") {
            Ok(_) => tracing::debug!("applied memory.swap.max=0"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tracing::debug!("memory.swap.max not present (no CONFIG_SWAP?); skipping");
            }
            Err(source) => {
                if let Err(e) = fs::remove_dir(&child) {
                    tracing::warn!(
                        path = %child.display(),
                        error = %e,
                        "post-fail cleanup: could not rmdir child cgroup; \
                         a retry with the same vm_id may surface AlreadyExists"
                    );
                }
                return Err(JailerError::Io {
                    path: swap_path,
                    source,
                });
            }
        }
    }

    if let Some(pct) = cfg.cpu_quota_pct {
        let quota_us = u64::from(pct).saturating_mul(CPU_PERIOD_US) / 100;
        let path = child.join("cpu.max");
        fs::write(&path, format!("{quota_us} {CPU_PERIOD_US}")).map_err(|source| {
            JailerError::Io {
                path: path.clone(),
                source,
            }
        })?;
        tracing::debug!(cpu_max_quota_us = quota_us, "applied cpu.max");
    }

    let procs = child.join("cgroup.procs");
    fs::write(&procs, std::process::id().to_string()).map_err(|source| JailerError::Io {
        path: procs.clone(),
        source,
    })?;
    tracing::debug!("attached self to child cgroup");

    // chroot into the per-VM rootfs if one was requested. Must
    // happen BEFORE the UID drop in `exec_into_worker`, because
    // `chroot(2)` needs CAP_SYS_CHROOT. After chrooting we also
    // chdir("/") — otherwise the cwd would still point at a path
    // outside the new root and relative lookups would escape via
    // the dot-dot trick. The worker binary path we exec into is
    // resolved AFTER chroot, so it must be reachable at the same
    // absolute path inside the rootfs. See G2 in
    // `docs/threat-model.md`.
    if let Some(rootfs) = &cfg.chroot_dir {
        tracing::info!(rootfs = %rootfs.display(), "chrooting into per-VM rootfs");
        std::os::unix::fs::chroot(rootfs).map_err(|source| JailerError::Chroot {
            path: rootfs.clone(),
            source,
        })?;
        std::env::set_current_dir("/").map_err(|source| JailerError::Chroot {
            path: PathBuf::from("/"),
            source,
        })?;
    }

    // exec into the worker. From here, errors only return on
    // failure; success replaces the process. If exec fails we'd
    // otherwise leave the child cgroup (with our PID still
    // attached) behind, which trips `AlreadyExists` on the next
    // retry with the same vm_id. Best-effort cleanup: move back
    // to the parent + rmdir the child. Cleanup failures are logged
    // but don't shadow the original Exec error.
    match exec_into_worker(&cfg) {
        Err(JailerError::Exec { binary, source }) => {
            cleanup_after_exec_failure(&parent, &child);
            Err(JailerError::Exec { binary, source })
        }
        other => other,
    }
}

/// On `exec()` failure, move this process back to `parent`'s
/// `cgroup.procs` (so we're no longer occupying `child`) and rmdir
/// the empty child cgroup. Best-effort — every step logs at `warn`
/// on failure and continues; the original exec error is what the
/// caller cares about.
///
/// When `cfg.chroot_dir` was set, the cgroupfs paths this function
/// touches no longer resolve (they are outside the new root). The
/// warn-log path handles that — nothing silently succeeds — but the
/// child cgroup leaks until the next spawn with the same `vm_id`
/// hits `JailerError::AlreadyExists` and the operator reconciles.
fn cleanup_after_exec_failure(parent: &Path, child: &Path) {
    let parent_procs = parent.join("cgroup.procs");
    if let Err(e) = fs::write(&parent_procs, std::process::id().to_string()) {
        tracing::warn!(
            path = %parent_procs.display(),
            error = %e,
            "exec-cleanup: failed to re-attach self to parent cgroup; child cgroup may not be rmdir-able"
        );
    }
    if let Err(e) = fs::remove_dir(child) {
        tracing::warn!(
            path = %child.display(),
            error = %e,
            "exec-cleanup: failed to rmdir child cgroup; manual `rmdir` may be needed before retry"
        );
    }
}

#[cfg(unix)]
fn exec_into_worker(cfg: &JailerConfig) -> Result<Infallible, JailerError> {
    use std::os::unix::process::CommandExt;
    use std::process::Command;
    let mut cmd = Command::new(&cfg.vmm_child_binary);
    cmd.arg("--socket").arg(&cfg.socket);
    if let Some(uid) = cfg.expected_peer_uid {
        cmd.arg("--expected-peer-uid").arg(uid.to_string());
    }
    // `CommandExt::gid` / `uid` are safe Rust and translate to
    // `setgid` / `setuid` just before `execve`. The order in which
    // we call the two builders doesn't matter — Rust's stdlib
    // always applies `setgid` before `setuid` — but we spell GID
    // first for readability so the "GID before UID" invariant is
    // obvious at the call site. See G2 in `docs/threat-model.md`.
    //
    // When the jailer runs as root (euid 0) and we set a UID via
    // `.uid()` without also setting an explicit group list, Rust's
    // stdlib calls `setgroups(0, NULL)` before `setuid` — the
    // supplementary groups the jailer inherited from the operator
    // service user are dropped on our behalf. That's the behaviour
    // G2 wants: the per-VM UID worker does not keep membership in
    // the operator's groups. (If the jailer lacks CAP_SETGID the
    // stdlib swallows `EPERM`, so this is best-effort rather than
    // enforced — operators who need the guarantee should still
    // launch the jailer under `setpriv --clear-groups`.)
    //
    // Consequence worth knowing: the dropped-UID worker also loses
    // membership in the `kvm` group (or whatever group owns
    // `/dev/kvm` under the typical `root:kvm 660` perms). If the
    // worker opens `/dev/kvm` after the drop, pass the kvm group
    // via `--run-as-gid` so the primary GID retains access, or
    // relax the device permissions.
    if let Some(gid) = cfg.run_as_gid {
        cmd.gid(gid);
    }
    if let Some(uid) = cfg.run_as_uid {
        cmd.uid(uid);
    }
    let err = cmd.exec();
    Err(JailerError::Exec {
        binary: cfg.vmm_child_binary.clone(),
        source: err,
    })
}

#[cfg(not(unix))]
fn exec_into_worker(cfg: &JailerConfig) -> Result<Infallible, JailerError> {
    // The jailer is fundamentally Linux-only (it manipulates the
    // cgroup v2 hierarchy), so this branch only exists so the
    // library half compiles on non-Unix dev hosts for unit tests.
    Err(JailerError::Exec {
        binary: cfg.vmm_child_binary.clone(),
        source: std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "exec() is Unix-only; jailer cannot run on this platform",
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> JailerConfig {
        JailerConfig {
            vm_id: 7,
            memory_limit_mib: None,
            cpu_quota_pct: None,
            socket: PathBuf::from("/tmp/vm-7.sock"),
            vmm_child_binary: PathBuf::from("/usr/local/bin/nanovm-vmm-child"),
            cgroup_parent: None,
            chroot_dir: None,
            run_as_uid: None,
            run_as_gid: None,
            expected_peer_uid: None,
        }
    }

    #[test]
    fn jailer_config_round_trips_chroot_dir() {
        let mut c = cfg();
        assert_eq!(c.chroot_dir, None);
        c.chroot_dir = Some(PathBuf::from("/var/lib/nanovm/rootfs-7"));
        assert_eq!(
            c.chroot_dir.as_deref(),
            Some(Path::new("/var/lib/nanovm/rootfs-7"))
        );
    }

    #[test]
    fn parse_proc_self_cgroup_finds_v2_line() {
        let txt = "0::/user.slice/user-1000.slice\n";
        assert_eq!(
            parse_own_cgroup_line(txt).unwrap(),
            "/user.slice/user-1000.slice"
        );
    }

    #[test]
    fn parse_proc_self_cgroup_skips_v1_lines_and_finds_v2() {
        let txt = "\
12:memory:/some/v1/cgroup
11:cpuacct,cpu:/another
0::/the/v2/cgroup
";
        assert_eq!(parse_own_cgroup_line(txt).unwrap(), "/the/v2/cgroup");
    }

    #[test]
    fn parse_proc_self_cgroup_errors_when_no_v2() {
        let txt = "12:memory:/v1\n11:cpu:/v1\n";
        assert!(matches!(
            parse_own_cgroup_line(txt).unwrap_err(),
            JailerError::NoCgroupV2
        ));
    }

    #[test]
    fn child_cgroup_path_joins_root_parent_and_vm_id() {
        let p = child_cgroup_path(Path::new("/user.slice"), 42);
        assert_eq!(p, PathBuf::from("/sys/fs/cgroup/user.slice/nanovm-vm-42"));
    }

    #[test]
    fn child_cgroup_path_handles_root_parent() {
        // Edge case: parent is `/` (root cgroup). We must avoid
        // joining a leading `/` because Path::push("/x") clobbers
        // the prefix.
        let p = child_cgroup_path(Path::new("/"), 3);
        assert_eq!(p, PathBuf::from("/sys/fs/cgroup/nanovm-vm-3"));
    }

    #[test]
    fn child_cgroup_path_does_not_double_prefix_absolute_cgroupfs_parent() {
        // Regression: `apply_isolation_and_exec` builds the parent
        // as `/sys/fs/cgroup/<own>`. If `child_cgroup_path` re-
        // prefixed CGROUP_ROOT, we'd get
        // `/sys/fs/cgroup/sys/fs/cgroup/<own>/...` and every cgroup
        // file write would target a non-existent path.
        let p = child_cgroup_path(Path::new("/sys/fs/cgroup/user.slice"), 7);
        assert_eq!(p, PathBuf::from("/sys/fs/cgroup/user.slice/nanovm-vm-7"));
    }

    #[test]
    fn child_cgroup_path_handles_cgroup_root_verbatim() {
        let p = child_cgroup_path(Path::new("/sys/fs/cgroup"), 11);
        assert_eq!(p, PathBuf::from("/sys/fs/cgroup/nanovm-vm-11"));
    }

    #[test]
    fn jailer_config_round_trips_run_as_uid_and_gid() {
        // Guard against accidentally dropping the two new fields in a
        // builder refactor. If a later change breaks the plumbing,
        // the jailer silently keeps running as the service UID — the
        // exact thing G2 asks us to stop doing.
        let mut c = cfg();
        c.run_as_uid = Some(65000);
        c.run_as_gid = Some(65000);
        assert_eq!(c.run_as_uid, Some(65000));
        assert_eq!(c.run_as_gid, Some(65000));
        // Default remains None so existing operators keep today's
        // behaviour until they opt in.
        let d = cfg();
        assert_eq!(d.run_as_uid, None);
        assert_eq!(d.run_as_gid, None);
    }

    #[test]
    fn required_controllers_reflects_caps() {
        let mut c = cfg();
        assert_eq!(required_controllers(&c), Vec::<&str>::new());
        c.memory_limit_mib = Some(128);
        assert_eq!(required_controllers(&c), vec!["memory"]);
        c.cpu_quota_pct = Some(50);
        assert_eq!(required_controllers(&c), vec!["memory", "cpu"]);
        c.memory_limit_mib = None;
        assert_eq!(required_controllers(&c), vec!["cpu"]);
    }

    #[test]
    fn check_controllers_passes_when_all_present() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().to_path_buf();
        fs::write(parent.join("cgroup.subtree_control"), "memory cpu io\n").unwrap();
        assert!(check_controllers(&parent, &["memory", "cpu"]).is_ok());
    }

    #[test]
    fn check_controllers_reports_missing_set() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().to_path_buf();
        fs::write(parent.join("cgroup.subtree_control"), "io\n").unwrap();
        match check_controllers(&parent, &["memory", "cpu"]) {
            Err(JailerError::ControllersMissing { missing, .. }) => {
                assert_eq!(missing, vec!["memory".to_owned(), "cpu".to_owned()]);
            }
            other => panic!("expected ControllersMissing, got {other:?}"),
        }
    }

    #[test]
    fn check_controllers_io_error_when_subtree_control_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let err = check_controllers(tmp.path(), &["memory"]).unwrap_err();
        assert!(matches!(err, JailerError::Io { .. }));
    }

    // ---- prepare_delegated_cgroup ----
    //
    // The real kernel enforces the "no internal processes" rule and
    // treats `cgroup.subtree_control` specially (append-only writes
    // of `+name`/`-name` tokens). We mimic the surface here with a
    // plain tempdir: a write of `+memory` appends "memory" to a
    // whitespace-separated token set, and the helper's job is to
    // leave that set containing every requested controller. These
    // tests don't claim to prove the kernel-level behaviour — the
    // integration test in `tests/end_to_end.rs` does that — but they
    // do pin down the file-level control flow: idempotence, the
    // early-return fast path, and the ControllersMissing surface
    // when the host can't expose a controller.

    fn stage_cgroup(dir: &Path, controllers: &str, subtree: &str) {
        fs::write(dir.join("cgroup.controllers"), format!("{controllers}\n")).unwrap();
        fs::write(dir.join("cgroup.subtree_control"), format!("{subtree}\n")).unwrap();
        fs::write(dir.join("cgroup.procs"), "").unwrap();
    }

    #[test]
    fn prepare_delegated_cgroup_is_a_noop_when_already_enabled() {
        let tmp = tempfile::tempdir().unwrap();
        stage_cgroup(tmp.path(), "cpu memory io pids", "cpu memory");
        prepare_delegated_cgroup(tmp.path(), &["cpu", "memory"]).unwrap();
        // No init leaf was created because the fast path returned.
        assert!(!tmp.path().join(INIT_LEAF).exists());
    }

    #[test]
    fn prepare_delegated_cgroup_errors_when_controllers_unavailable() {
        let tmp = tempfile::tempdir().unwrap();
        stage_cgroup(tmp.path(), "pids", ""); // no cpu/memory offered
        let err = prepare_delegated_cgroup(tmp.path(), &["cpu", "memory"]).unwrap_err();
        match err {
            JailerError::ControllersMissing { missing, parent } => {
                assert_eq!(parent, tmp.path());
                let mut got = missing;
                got.sort();
                assert_eq!(got, vec!["cpu".to_owned(), "memory".to_owned()]);
            }
            other => panic!("expected ControllersMissing, got {other:?}"),
        }
        // We bailed before creating anything.
        assert!(!tmp.path().join(INIT_LEAF).exists());
    }

    #[test]
    fn strip_init_leaf_segments_removes_trailing_init_leaves() {
        // Single trailing leaf.
        assert_eq!(
            strip_init_leaf_segments(Path::new("/foo/bar/nanovm-jailer-init")),
            PathBuf::from("/foo/bar")
        );
        // Nested buggy stack of leaves.
        assert_eq!(
            strip_init_leaf_segments(Path::new("/foo/nanovm-jailer-init/nanovm-jailer-init")),
            PathBuf::from("/foo")
        );
        // A path whose last segment just happens to contain the
        // leaf name but isn't equal to it must be left alone.
        assert_eq!(
            strip_init_leaf_segments(Path::new("/foo/nanovm-jailer-init-override")),
            PathBuf::from("/foo/nanovm-jailer-init-override")
        );
        // No match → identity.
        assert_eq!(
            strip_init_leaf_segments(Path::new("/foo/bar")),
            PathBuf::from("/foo/bar")
        );
    }

    #[test]
    fn prepare_delegated_cgroup_empty_needed_is_noop() {
        let tmp = tempfile::tempdir().unwrap();
        // Deliberately don't stage anything: an empty needed list
        // must not touch the filesystem.
        prepare_delegated_cgroup(tmp.path(), &[]).unwrap();
        assert!(!tmp.path().join("cgroup.subtree_control").exists());
        assert!(!tmp.path().join(INIT_LEAF).exists());
    }
}
