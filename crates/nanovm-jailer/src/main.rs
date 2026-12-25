//! `nanovm-jailer` — per-VM cgroup setup + `execve()` into the
//! `nanovm-vmm-child` worker.
//!
//! Invocation:
//! ```text
//! nanovm-jailer \
//!   --vm-id 1 \
//!   --memory-limit-mib 256 \
//!   --cpu-quota-pct 50 \
//!   --vmm-child-binary /usr/local/bin/nanovm-vmm-child \
//!   --socket /var/run/nanovm/vm-1.sock
//! ```
//!
//! On success the process is replaced by `nanovm-vmm-child` with
//! the per-VM cgroup already in place. On failure (cgroup not
//! delegated, leftover dir, EACCES, etc.) the jailer exits non-zero
//! with an actionable diagnostic on stderr.
//!
//! See the crate README for the full architecture and demo recipe.

#![forbid(unsafe_code)]

use std::path::PathBuf;

use clap::Parser;

use nanovm_jailer::{apply_isolation_and_exec, JailerConfig};

#[derive(Debug, Parser)]
#[command(
    name = "nanovm-jailer",
    version,
    about = "Set up a per-VM cgroup v2 and exec into nanovm-vmm-child."
)]
struct Args {
    /// Numeric VM id. Used to name the per-VM cgroup directory.
    #[arg(long)]
    vm_id: u64,

    /// Memory cap in MiB. Omit to skip `memory.max`.
    #[arg(long)]
    memory_limit_mib: Option<u64>,

    /// CPU quota in percent-of-one-CPU. Omit to skip `cpu.max`.
    /// 100 = one CPU, 50 = half a CPU, 200 = two CPUs.
    #[arg(long)]
    cpu_quota_pct: Option<u32>,

    /// Absolute path to the `nanovm-vmm-child` binary. We don't
    /// search `$PATH`: explicit is safer for a privileged helper.
    #[arg(long)]
    vmm_child_binary: PathBuf,

    /// Unix socket path passed through to the worker as `--socket`.
    #[arg(long)]
    socket: PathBuf,

    /// Override the parent cgroup directory. Defaults to whichever
    /// cgroup we landed in (read from `/proc/self/cgroup`).
    #[arg(long)]
    cgroup_parent: Option<PathBuf>,

    /// Absolute path to a per-VM rootfs. When set, the jailer
    /// calls `chroot(2)` into this directory before `execve`.
    /// Needs `CAP_SYS_CHROOT` at jailer-run time. Inside the
    /// rootfs you must stage: the worker binary at the SAME
    /// absolute path as `--vmm-child-binary`, any shared
    /// libraries it needs, the parent directory of `--socket`,
    /// `/dev/kvm` (bind-mounted or `mknod`d; readable by
    /// `--run-as-gid`), and `/proc` / `/sys` if the worker uses
    /// them. See `JailerConfig::chroot_dir` for the full list.
    #[arg(long)]
    chroot_dir: Option<PathBuf>,

    /// Drop to this UID before `execve()`. Omit to keep the
    /// jailer's own UID. Pair with a distinct UID per VM to close
    /// G2 from the threat model. When the jailer runs as root,
    /// Rust's stdlib also calls `setgroups(0, NULL)` so the
    /// worker loses the operator's supplementary groups — set
    /// `--run-as-gid` to the kvm group if the worker opens
    /// `/dev/kvm` after the drop.
    #[arg(long)]
    run_as_uid: Option<u32>,

    /// Drop to this GID before `execve()`. Omit to keep the
    /// jailer's own GID. On a typical `root:kvm 660` /dev/kvm,
    /// pass the kvm group here so the worker can still open it.
    #[arg(long)]
    run_as_gid: Option<u32>,

    /// Forwarded verbatim to the worker as `--expected-peer-uid`. The
    /// worker then enforces SO_PEERCRED against this value before it
    /// processes any frames. Omit to let the worker run without
    /// peer-UID enforcement (today's default). Closes G11 from
    /// `docs/threat-model.md`.
    #[arg(long)]
    expected_peer_uid: Option<u32>,
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    // Reject a relative `--vmm-child-binary` up front. The jailer
    // is intended to run with elevated privileges; accepting a
    // relative path would let an attacker who controls our cwd
    // substitute a binary we never intended to run. Same posture
    // Firecracker's jailer takes.
    if !args.vmm_child_binary.is_absolute() {
        anyhow::bail!(
            "--vmm-child-binary must be an absolute path; got {:?}",
            args.vmm_child_binary
        );
    }
    if let Some(dir) = &args.chroot_dir {
        if !dir.is_absolute() {
            anyhow::bail!("--chroot-dir must be an absolute path; got {:?}", dir);
        }
    }
    let cfg = JailerConfig {
        vm_id: args.vm_id,
        memory_limit_mib: args.memory_limit_mib,
        cpu_quota_pct: args.cpu_quota_pct,
        socket: args.socket,
        vmm_child_binary: args.vmm_child_binary,
        cgroup_parent: args.cgroup_parent,
        chroot_dir: args.chroot_dir,
        run_as_uid: args.run_as_uid,
        run_as_gid: args.run_as_gid,
        expected_peer_uid: args.expected_peer_uid,
    };
    // apply_isolation_and_exec returns Infallible on success
    // (process replaced). Anything reaching us here is an error.
    match apply_isolation_and_exec(cfg) {
        Ok(infallible) => match infallible {},
        Err(e) => Err(e.into()),
    }
}
