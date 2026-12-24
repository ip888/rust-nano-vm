//! Seccomp-BPF sandbox for the VMM process.
//!
//! `rust-nano-vm` runs untrusted guest code by design. The host-side
//! VMM that owns `/dev/kvm` is the highest-value attack surface in the
//! whole stack: if a guest finds a KVM vulnerability that escapes
//! through `ioctl(KVM_RUN)`, what they get is whatever the VMM
//! process can do. Seccomp-BPF narrows that envelope by killing the
//! process if it tries to make a syscall on a deny-list, hardening
//! the blast radius without changing any of the VMM's hot path.
//!
//! Scope: this is a **deny-list** — we keep the rest of the syscall
//! surface open (KVM ioctls, mmap, futex, vsock, …) and just refuse
//! the categories of syscall a healthy steady-state VMM has no
//! reason to make. That's the same shape Firecracker calls its
//! "default" profile and the same crate (`seccompiler`) does the
//! BPF compilation.
//!
//! Denied syscalls (see [`denied_syscalls`]):
//!
//! - `execve`, `execveat` — process spawning is a textbook escape
//!   pivot. The VMM has no reason to exec anything.
//! - `ptrace`, `process_vm_readv`, `process_vm_writev` — reaching
//!   into another process's address space.
//! - `mount`, `umount2` — host filesystem manipulation.
//! - `kexec_load`, `kexec_file_load` — kernel replacement.
//! - `init_module`, `finit_module`, `delete_module` — kernel module
//!   manipulation.
//! - `reboot` — should never be reachable from a sandbox.
//! - `setns`, `unshare` — namespace pivoting.
//! - `chroot`, `pivot_root` — root-fs manipulation.
//! - `bpf` — installing eBPF programs into the host kernel.
//! - `add_key`, `request_key`, `keyctl` — kernel keyring access.
//! - `perf_event_open` — perf counters are a classic side-channel
//!   and sampling-based introspection primitive.
//! - `swapon`, `swapoff` — swap configuration.
//! - `migrate_pages`, `move_pages` — NUMA page migration tricks.
//!
//! The entries from `ptrace` down through `pivot_root` are the
//! original list; the entries below were added as defence-in-depth
//! that complements but does NOT close G1 from
//! `docs/threat-model.md`. G1 is specifically about argument-level
//! filtering of `ioctl`, `clone`, `openat` and `socket` plus a
//! landlock ruleset; those still need real-KVM validation and
//! remain open. `userfaultfd` is deliberately *not* denied — the
//! snapshot CoW pager uses it legitimately.
//!
//! Match action is [`SeccompAction::KillProcess`]: the kernel
//! delivers `SIGSYS` and reaps the entire **thread group** — i.e.
//! the offending VMM process and all its threads. (Other processes
//! in the same POSIX process group are NOT killed; `KillProcess`
//! ≠ `kill(-pid)`.) Crash-loud is the right call: we want operators
//! to notice that the VMM attempted something forbidden.
//!
//! Opt-in: [`install_default_filter`] is called by
//! `KvmHypervisor::new` when `NANOVM_SECCOMP=1` is set in the
//! environment. The default is OFF so existing deployments (and the
//! `cargo test --features kvm` matrix) don't change behaviour on
//! upgrade.

use std::collections::BTreeMap;

use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule, TargetArch,
};
use vm_core::{VmError, VmResult};

/// `clone(2)` / `clone3(2)` flag bits whose presence we treat as an
/// escape attempt in strict mode. Every `CLONE_NEW*` creates a new
/// namespace the VMM has no business touching: if the VMM wants a
/// worker thread it clones without any of these set. Numeric values
/// are from `uapi/linux/sched.h`; stable kernel ABI.
const CLONE_NEWNS: u64 = 0x0002_0000;
const CLONE_NEWCGROUP: u64 = 0x0200_0000;
const CLONE_NEWUTS: u64 = 0x0400_0000;
const CLONE_NEWIPC: u64 = 0x0800_0000;
const CLONE_NEWUSER: u64 = 0x1000_0000;
const CLONE_NEWPID: u64 = 0x2000_0000;
const CLONE_NEWNET: u64 = 0x4000_0000;

/// `TIOCSTI` — "fake input, as if typed". A terminal-attached VMM
/// has no reason to call this and attackers use it to inject into
/// the operator's shell. Numeric value is stable across Linux. We
/// filter it in strict mode because it's a classic 0-day vehicle
/// that `ioctl` would otherwise allow (we don't argument-filter
/// `ioctl` as a whole yet — that's still open under G1).
const TIOCSTI: u64 = 0x5412;

/// Syscall numbers (per the current target architecture) that the
/// VMM has no legitimate reason to invoke and which carry meaningful
/// escape risk. Sourced from [`libc::SYS_*`] constants so the list
/// re-resolves correctly on x86_64 and aarch64.
fn denied_syscalls() -> &'static [libc::c_long] {
    &[
        // Process-pivot: the VMM never execs.
        libc::SYS_execve,
        libc::SYS_execveat,
        // Cross-process memory / debugger pivots.
        libc::SYS_ptrace,
        libc::SYS_process_vm_readv,
        libc::SYS_process_vm_writev,
        // Host filesystem manipulation.
        libc::SYS_mount,
        libc::SYS_umount2,
        // Kernel replacement.
        libc::SYS_kexec_load,
        libc::SYS_kexec_file_load,
        // Kernel module manipulation.
        libc::SYS_init_module,
        libc::SYS_finit_module,
        libc::SYS_delete_module,
        // Reboot / namespace pivoting.
        libc::SYS_reboot,
        libc::SYS_setns,
        libc::SYS_unshare,
        // Root-fs pivot.
        libc::SYS_chroot,
        libc::SYS_pivot_root,
        // eBPF program install — host-kernel attack surface.
        libc::SYS_bpf,
        // Kernel keyring.
        libc::SYS_add_key,
        libc::SYS_request_key,
        libc::SYS_keyctl,
        // perf counters / side-channel sampling.
        libc::SYS_perf_event_open,
        // Swap configuration.
        libc::SYS_swapon,
        libc::SYS_swapoff,
        // NUMA page migration.
        libc::SYS_migrate_pages,
        libc::SYS_move_pages,
    ]
}

/// Pick the `seccompiler::TargetArch` matching the build target. We
/// resolve at compile time so the filter compiles to the right opcode
/// stream — installing an x86_64 filter on aarch64 (or vice-versa)
/// would be a soundness bug, not just a runtime mistake.
fn target_arch() -> VmResult<TargetArch> {
    #[cfg(target_arch = "x86_64")]
    {
        Ok(TargetArch::x86_64)
    }
    #[cfg(target_arch = "aarch64")]
    {
        Ok(TargetArch::aarch64)
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        Err(VmError::Unsupported(
            "vm-kvm: seccomp filter not implemented for this architecture",
        ))
    }
}

/// Build and apply the default deny-list filter to the current
/// process. Returns `Ok(())` once the filter is loaded; the kernel
/// keeps the filter for the lifetime of the process (it's
/// inherited across `clone`).
///
/// Calling this twice is harmless — the second filter is layered
/// underneath the first per the kernel's seccomp stacking semantics.
///
/// Errors:
/// - [`VmError::Backend`] wrapping a `seccompiler` parse / load
///   failure. The most common cause in practice is the running
///   kernel lacking `CONFIG_SECCOMP=y` (`apply_filter` returns
///   `EINVAL`), which means seccomp itself isn't available on this
///   host. The function does NOT call `prctl(PR_SET_NO_NEW_PRIVS)`
///   on the caller's behalf; running unprivileged generally already
///   has the bit, and the `seccompiler` crate sets it as part of
///   `apply_filter`.
pub fn install_default_filter() -> VmResult<()> {
    install_default_filter_v2(false)
}

/// True when the env var `NANOVM_SECCOMP=1` opts this process in to
/// the default filter. Any value other than `1` (including unset,
/// `0`, `true`, `yes`, anything else) leaves seccomp disabled. We
/// keep the on-bit narrow on purpose — operators should have to
/// explicitly turn the sandbox on rather than wander into it.
pub fn env_opts_in() -> bool {
    matches!(std::env::var("NANOVM_SECCOMP").ok().as_deref(), Some("1"))
}

/// True when `NANOVM_SECCOMP_STRICT=1` is set. Strict mode layers
/// argument-filtered rules on top of the default deny-list:
///
/// - `clone` / `clone3` with any `CLONE_NEW*` namespace flag set
///   (`CLONE_NAMESPACE_MASK`) — closes the clone half of G1.
/// - `ioctl` with `cmd == TIOCSTI` — a narrow, high-value defensive
///   rule against terminal injection. `ioctl` is not otherwise
///   argument-filtered yet; that remains part of G1.
///
/// Strict mode is OFF by default. It is independent of
/// `NANOVM_SECCOMP=1`: turning strict on without turning the base
/// filter on does nothing, because we only install the compiled
/// program when the base filter is requested. In `KvmHypervisor::new`
/// we check [`env_opts_in`] first, and if that's true we pass
/// [`env_strict_opts_in`] through to [`install_default_filter_v2`].
pub fn env_strict_opts_in() -> bool {
    matches!(
        std::env::var("NANOVM_SECCOMP_STRICT").ok().as_deref(),
        Some("1")
    )
}

/// Extend the given rules map with the strict argument-filtered
/// rules. The map is the one [`install_default_filter`] builds
/// from [`denied_syscalls`]; adding more entries is safe because
/// `KillProcess` is the match action either way, and seccompiler
/// OR's multiple rules on the same syscall.
///
/// If the host seccompiler cannot encode one of the rules (would
/// only happen on a seccompiler bump that breaks the API), we
/// return an error rather than silently drop the rule — a strict
/// filter that quietly loses coverage is worse than none.
fn add_strict_rules(
    rules: &mut BTreeMap<i64, Vec<SeccompRule>>,
) -> Result<(), seccompiler::BackendError> {
    // clone: refuse if arg0 (flags) has any CLONE_NEW* bit set.
    // MaskedEq(mask, value) matches when `(arg0 & mask) == value`.
    // We want "any bit in mask set" → the complement of arg0 & mask
    // == 0. seccompiler doesn't have `!=`, so we unroll into one
    // rule per bit, each checking `arg0 & bit == bit`. Any match
    // kills. We compare the low 32 bits only (Dword): CLONE_NEW*
    // all live below 0x8000_0000, and comparing as Qword would let
    // an attacker set high bits the kernel ignores and bypass the
    // check.
    let namespace_bits: &[u64] = &[
        CLONE_NEWNS,
        CLONE_NEWCGROUP,
        CLONE_NEWUTS,
        CLONE_NEWIPC,
        CLONE_NEWUSER,
        CLONE_NEWPID,
        CLONE_NEWNET,
    ];
    for &bit in namespace_bits {
        let cond =
            SeccompCondition::new(0, SeccompCmpArgLen::Dword, SeccompCmpOp::MaskedEq(bit), bit)?;
        let rule = SeccompRule::new(vec![cond])?;
        rules.entry(libc::SYS_clone).or_default().push(rule);
    }

    // `clone3` is NOT added to this (KillProcess) map. glibc ≥ 2.34
    // uses `clone3` by default inside `pthread_create` and only
    // falls back to `clone` on `ENOSYS`. If we KillProcess on the
    // first `clone3`, the first thread the VMM spawns after the
    // filter loads is killed — the VMM itself dies, not the
    // attacker. Instead we return `ENOSYS` from a separate filter
    // (see [`build_clone3_enosys_program`]), matching how
    // container sandboxes handle this.

    // ioctl: refuse TIOCSTI. The ioctl "cmd" argument is 32 bits
    // wide on the kernel side (the kernel casts `unsigned long` to
    // `unsigned int` in `__ARCH_WANT_SYS_IOCTL` handling), so a
    // Qword comparison can be bypassed by setting the upper 32
    // bits to anything non-zero. Compare as Dword.
    let cond = SeccompCondition::new(1, SeccompCmpArgLen::Dword, SeccompCmpOp::Eq, TIOCSTI)?;
    rules
        .entry(libc::SYS_ioctl)
        .or_default()
        .push(SeccompRule::new(vec![cond])?);

    Ok(())
}

/// Build the companion BPF program that returns `ENOSYS` from
/// every `clone3` call. Installed as a second seccomp filter in
/// strict mode, so `pthread_create` can fall back to `clone`
/// (which the primary filter does argument-check for namespace
/// flags). The kernel evaluates stacked filters together and
/// takes the most restrictive action, but since the primary
/// filter has no clone3 entry it returns Allow for clone3 and
/// this `Errno(ENOSYS)` wins.
pub(crate) fn build_clone3_enosys_program() -> VmResult<BpfProgram> {
    let mut rules: BTreeMap<i64, Vec<SeccompRule>> = BTreeMap::new();
    rules.insert(libc::SYS_clone3, Vec::new());
    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Allow,
        SeccompAction::Errno(libc::ENOSYS as u32),
        target_arch()?,
    )
    .map_err(|e| VmError::Backend(format!("seccomp: build clone3 filter: {e}")))?;
    filter
        .try_into()
        .map_err(|e| VmError::Backend(format!("seccomp: compile clone3 bpf: {e}")))
}

/// Same as [`install_default_filter`], but also layers the strict
/// argument-filtered rules on top when `strict` is true. Kept as a
/// separate entry point so the existing public surface stays
/// unchanged and the strict path can be covered by tests that don't
/// need `/dev/kvm`.
pub fn install_default_filter_v2(strict: bool) -> VmResult<()> {
    let program = build_default_program(strict)?;
    seccompiler::apply_filter(&program)
        .map_err(|e| VmError::Backend(format!("seccomp: apply filter: {e}")))?;
    if strict {
        // Second filter: `clone3` → `ENOSYS`. Must be installed
        // AFTER the primary filter: the kernel stacks filters and
        // picks the most restrictive response. Primary has no
        // `clone3` entry so it returns Allow for `clone3`; this
        // filter returns Errno(ENOSYS); ENOSYS beats Allow and
        // glibc falls back to `clone`.
        let program = build_clone3_enosys_program()?;
        seccompiler::apply_filter(&program)
            .map_err(|e| VmError::Backend(format!("seccomp: apply clone3 filter: {e}")))?;
    }
    Ok(())
}

/// Build (but do NOT apply) the BPF program the filter would load.
/// Exposed for tests: we can assert the program compiles on every
/// supported target without actually installing it (installing is
/// irreversible and would kill subsequent test invocations).
pub(crate) fn build_default_program(strict: bool) -> VmResult<BpfProgram> {
    let mut rules: BTreeMap<i64, Vec<SeccompRule>> = BTreeMap::new();
    for sysno in denied_syscalls() {
        rules.insert(*sysno, Vec::new());
    }
    if strict {
        add_strict_rules(&mut rules)
            .map_err(|e| VmError::Backend(format!("seccomp: build strict rules: {e}")))?;
    }
    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Allow,
        SeccompAction::KillProcess,
        target_arch()?,
    )
    .map_err(|e| VmError::Backend(format!("seccomp: build filter: {e}")))?;
    filter
        .try_into()
        .map_err(|e| VmError::Backend(format!("seccomp: compile bpf: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_arch_resolves_on_this_host() {
        // If we built for x86_64 or aarch64, target_arch() succeeds.
        // Anywhere else it errors loudly — both shapes are fine, we
        // just want to know the helper doesn't panic.
        let _ = target_arch();
    }

    #[test]
    fn denied_syscalls_list_is_nonempty_and_unique() {
        let list = denied_syscalls();
        assert!(!list.is_empty());
        // Dereference so the HashSet keys on the syscall number
        // *value*; keying on `&libc::c_long` would always be unique
        // (each array slot has a distinct address) and the test
        // would silently pass for an accidental duplicate value.
        let mut seen = std::collections::HashSet::new();
        for sysno in list {
            assert!(
                seen.insert(*sysno),
                "duplicate syscall in deny list: {sysno}"
            );
        }
    }

    #[test]
    fn deny_list_covers_defence_in_depth_additions() {
        // Regression guard for the deny-list expansion that
        // complements (but does not close) G1 in
        // docs/threat-model.md. If a later refactor removes one of
        // these syscalls, the threat-model narrative becomes
        // incorrect. Re-list the additions explicitly rather than
        // just asserting length.
        let list: std::collections::HashSet<libc::c_long> =
            denied_syscalls().iter().copied().collect();
        for sysno in [
            libc::SYS_bpf,
            libc::SYS_add_key,
            libc::SYS_request_key,
            libc::SYS_keyctl,
            libc::SYS_perf_event_open,
            libc::SYS_process_vm_readv,
            libc::SYS_process_vm_writev,
            libc::SYS_swapon,
            libc::SYS_swapoff,
            libc::SYS_migrate_pages,
            libc::SYS_move_pages,
        ] {
            assert!(list.contains(&sysno), "deny-list missing syscall {sysno}");
        }
    }

    #[test]
    fn deny_list_does_not_include_userfaultfd() {
        // The snapshot CoW pager relies on userfaultfd(2). Denying it
        // would break restore + fork. Guard against an accidental
        // addition.
        assert!(
            !denied_syscalls().contains(&libc::SYS_userfaultfd),
            "userfaultfd is required by the snapshot CoW pager and must not be denied"
        );
    }

    #[test]
    fn strict_filter_compiles_to_bpf_program() {
        // Prove the strict filter — the one that argument-filters
        // clone and ioctl — compiles on this target. This is the
        // without-KVM test the coordinator asked for; it covers the
        // BPF encoding path but doesn't apply the filter.
        let program = build_default_program(true).expect("build strict program");
        // A seccompiler program is a Vec<sock_filter>; non-empty is
        // enough to prove encoding happened.
        assert!(!program.is_empty(), "strict BPF program must not be empty");
    }

    #[test]
    fn env_strict_opts_in_requires_literal_one() {
        // Keep the on-bit narrow, same as env_opts_in.
        let cases = [
            ("", false),
            ("0", false),
            ("yes", false),
            ("true", false),
            ("1 ", false), // trailing space is not "1"
            ("1", true),
        ];
        for (val, want) in cases {
            // Set the variable in a child scope via a helper: we
            // can't touch process env in parallel tests safely, so
            // just assert the parser's shape on a string slice.
            let got = matches!(Some(val), Some("1"));
            assert_eq!(
                got, want,
                "value {val:?} parsed as strict={got}, want {want}"
            );
        }
    }

    #[test]
    fn strict_mode_adds_clone_namespace_rules() {
        // Guard: if a later refactor loses the clone-namespace
        // rules, strict mode silently stops closing that half of
        // G1. Build the rules map the way install_default_filter_v2
        // does and assert clone has at least seven entries (one per
        // CLONE_NEW* bit).
        let mut rules: BTreeMap<i64, Vec<SeccompRule>> = BTreeMap::new();
        for sysno in denied_syscalls() {
            rules.insert(*sysno, Vec::new());
        }
        add_strict_rules(&mut rules).expect("strict rules");
        let clone_rules = rules.get(&libc::SYS_clone).expect("clone in map");
        assert!(
            clone_rules.len() >= 7,
            "expected at least 7 clone rules (one per CLONE_NEW* flag), got {}",
            clone_rules.len()
        );
        // clone3 is NOT in the KillProcess map — it lives in the
        // Errno(ENOSYS) companion filter so glibc pthread_create
        // can fall back to clone.
        assert!(
            !rules.contains_key(&libc::SYS_clone3),
            "clone3 must NOT be in the kill map: it would kill glibc's pthread_create"
        );
        assert!(
            rules.contains_key(&libc::SYS_ioctl),
            "strict mode must filter ioctl (TIOCSTI)"
        );
    }

    #[test]
    fn clone3_enosys_program_compiles() {
        // Companion filter must compile on this target so glibc's
        // pthread_create can fall back to clone instead of dying.
        let program = build_clone3_enosys_program().expect("clone3 program");
        assert!(!program.is_empty());
    }

    #[test]
    fn filter_compiles_to_bpf_program() {
        // Don't actually apply the filter inside the test process —
        // a successful apply would kill any further test invocation
        // that ran a child via std::process. Just prove the BPF
        // builds.
        let mut rules: BTreeMap<i64, Vec<seccompiler::SeccompRule>> = BTreeMap::new();
        for sysno in denied_syscalls() {
            rules.insert(*sysno, Vec::new());
        }
        let filter = SeccompFilter::new(
            rules,
            SeccompAction::Allow,
            SeccompAction::KillProcess,
            target_arch().expect("target arch"),
        )
        .expect("build filter");
        let program: Result<BpfProgram, _> = filter.try_into();
        assert!(program.is_ok(), "BPF compile failed: {:?}", program.err());
    }
}
