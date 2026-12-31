//! `nanovm-vmm-child` — single-VM VMM worker binary.
//!
//! Listens on a Unix socket the orchestrator picks for us, accepts
//! exactly one connection, and runs the vmm-ipc request/response
//! loop until the peer sends `Shutdown` or disconnects.
//!
//! Wired into the per-VM cgroup isolation arc (PR-3 lands the
//! jailer that creates the cgroup before exec'ing into this
//! binary). PR-4 wires the control-plane orchestrator into spawning
//! one of us per VM. Today the binary stands on its own and is
//! exercised by integration tests.

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use tokio::net::UnixListener;
use vm_core::Hypervisor;

#[cfg(feature = "kvm")]
use vm_kvm::KvmHypervisor;
#[cfg(not(feature = "kvm"))]
use vm_mock::MockHypervisor;

#[derive(Debug, Parser)]
#[command(
    name = "nanovm-vmm-child",
    version,
    about = "Single-VM VMM worker. Speaks vmm-ipc on a Unix socket."
)]
struct Args {
    /// Path the orchestrator will connect to. The worker
    /// `bind()`s here; the file is removed before bind so a leftover
    /// socket from a crashed predecessor doesn't block startup. The
    /// orchestrator is responsible for `unlink`ing on shutdown if
    /// it cares about the leftover.
    #[arg(long)]
    socket: PathBuf,

    /// Only accept the socket's peer when its effective UID matches
    /// this value. Omit to disable the check (today's default, kept
    /// so existing operators don't break on upgrade). Closes G11
    /// from `docs/threat-model.md`: the Unix socket lives in a
    /// shared directory and filesystem permissions alone are weak
    /// defence in depth. Filled in by the fleet with the orchestrator's
    /// own effective UID.
    #[arg(long)]
    expected_peer_uid: Option<u32>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    // Tracing to stderr — stdout is reserved in case a future
    // milestone uses it for an out-of-band stream (e.g. exec_stream
    // chunks); for now stdout is unused but we keep the discipline.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let _ = std::fs::remove_file(&args.socket);
    let listener = UnixListener::bind(&args.socket)?;
    tracing::info!(socket = %args.socket.display(), "nanovm-vmm-child listening");

    // Backend selection is a compile-time toggle so the binary is
    // one path — no runtime env var, no dispatch. `Dockerfile.kvm`
    // builds with `--features kvm` for production; dev builds
    // (macOS, CI without /dev/kvm) keep the mock.
    #[cfg(feature = "kvm")]
    let hv: Arc<dyn Hypervisor> = {
        tracing::info!("backend: kvm (KvmHypervisor, opening /dev/kvm)");
        Arc::new(KvmHypervisor::new()?)
    };
    #[cfg(not(feature = "kvm"))]
    let hv: Arc<dyn Hypervisor> = {
        tracing::info!("backend: mock (MockHypervisor, no /dev/kvm)");
        Arc::new(MockHypervisor::new())
    };

    // Wait for exactly one connection — the orchestrator's. Race
    // it against Ctrl-C / SIGTERM so an idle worker doesn't hang
    // around if the operator wants it gone before the orchestrator
    // ever connected.
    let stream = tokio::select! {
        accepted = listener.accept() => {
            let (stream, _addr) = accepted?;
            stream
        }
        _ = tokio::signal::ctrl_c() => {
            tracing::info!("received Ctrl-C before accept, exiting");
            return Ok(());
        }
    };

    // G11: verify the peer's effective UID over SO_PEERCRED before we
    // process any frames. The socket lives in a shared directory, so
    // mode bits alone don't prove the caller is the orchestrator.
    // `tokio::net::UnixStream::peer_cred` wraps `getsockopt(SO_PEERCRED)`
    // on Linux.
    //
    // IMPORTANT: the check compares the connector's EUID (what
    // SO_PEERCRED latches at connect(2) time) against the EUID the
    // *fleet* told us to expect via `--expected-peer-uid`. This worker
    // may be running under a *different* EUID than the fleet (jailer's
    // `--run-as-uid` from PR 350, G2), and that is fine: the identity
    // we want to prove is the identity of whoever is talking to us, not
    // our own. We never compare against `getuid()` of this process.
    match stream.peer_cred() {
        Ok(cred) => {
            let peer_uid = cred.uid();
            if let Some(expected) = args.expected_peer_uid {
                if peer_uid != expected {
                    tracing::error!(
                        peer_uid,
                        expected,
                        peer_pid = ?cred.pid(),
                        "peer UID does not match --expected-peer-uid; rejecting connection"
                    );
                    anyhow::bail!("peer UID {peer_uid} does not match expected {expected}");
                }
                tracing::info!(
                    peer_uid,
                    peer_pid = ?cred.pid(),
                    "peer UID matches expected; accepting connection"
                );
            } else {
                tracing::info!(
                    peer_uid,
                    peer_pid = ?cred.pid(),
                    "accepted connection (peer UID check disabled; pass --expected-peer-uid to enforce)"
                );
            }
        }
        Err(e) => {
            // Reading SO_PEERCRED is a Linux-first primitive; if the
            // kernel refuses we can't verify the peer, so we fail
            // closed only when enforcement was requested.
            if args.expected_peer_uid.is_some() {
                tracing::error!(error = %e, "peer_cred() failed; cannot verify peer");
                anyhow::bail!("peer_cred() failed: {e}");
            }
            tracing::warn!(error = %e, "peer_cred() failed; continuing (enforcement disabled)");
        }
    }

    let (reader, writer) = stream.into_split();

    // Drive the serve loop, but bail out cleanly on Ctrl-C / SIGTERM
    // mid-conversation. The transport closing under us is handled
    // inside serve as a clean shutdown.
    tokio::select! {
        result = nanovm_vmm_child::serve(hv, reader, writer) => {
            result?;
        }
        _ = tokio::signal::ctrl_c() => {
            tracing::info!("received Ctrl-C, exiting serve loop");
        }
    }

    Ok(())
}
