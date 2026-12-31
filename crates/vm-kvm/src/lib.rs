//! KVM-backed [`Hypervisor`] implementation.
//!
//! Scope: M0 ships only the skeleton. Real boot (kernel load, vCPU run,
//! serial console) arrives in M1 behind the `kvm` feature flag. Keeping the
//! heavy dependencies (`kvm-ioctls`, `vm-memory`, `linux-loader`) off the
//! default build ensures `cargo build --workspace` stays portable — in
//! particular this crate compiles cleanly in the gVisor sandbox that has no
//! `/dev/kvm`.
//!
//! `vm-kvm` now contains a small amount of required `unsafe` code for the
//! KVM userspace ABI: registering guest RAM requires passing a host virtual
//! address to `KVM_SET_USER_MEMORY_REGION`, and the safety invariants are
//! documented at each call site.

#![warn(missing_docs)]

#[cfg(feature = "kvm")]
mod cgroups;
#[cfg(feature = "kvm")]
mod seccomp;
#[cfg(feature = "kvm")]
mod timing;
#[cfg(feature = "kvm")]
mod virtio_net_dev;
#[cfg(feature = "kvm")]
mod vmstate;

// Public re-export so integration tests (and downstream callers that
// want to install the sandbox before opening /dev/kvm themselves)
// can reach `install_default_filter` without going through the
// `KvmHypervisor::new` env-var bootstrap.
#[cfg(feature = "kvm")]
pub use seccomp::{install_default_filter, install_default_filter_v2};

// Same shape as the seccomp re-export above: lets integration tests
// and out-of-tree callers apply the v1 cgroup caps without going
// through `KvmHypervisor::new`.
#[cfg(feature = "kvm")]
pub use cgroups::install_default_limits;

#[cfg(feature = "kvm")]
use vm_core::VmEndpoint;
use vm_core::{
    GuestExecRequest, GuestExecResult, Hypervisor, SnapshotId, SnapshotMeta, VmConfig, VmError,
    VmHandle, VmId, VmMeta, VmResult, VmState,
};

#[cfg(feature = "kvm")]
use std::collections::HashMap;
#[cfg(feature = "kvm")]
use std::fs::File;
#[cfg(feature = "kvm")]
use std::io::{self, Read, Write};
#[cfg(feature = "kvm")]
use std::mem;
#[cfg(feature = "kvm")]
use std::path::{Path, PathBuf};
#[cfg(feature = "kvm")]
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
#[cfg(feature = "kvm")]
use std::sync::{Arc, Condvar, Mutex, OnceLock};
#[cfg(feature = "kvm")]
use std::thread::{self, JoinHandle};

#[cfg(feature = "kvm")]
use kvm_bindings::{
    kvm_fpu, kvm_pit_config, kvm_regs, kvm_segment, kvm_sregs, kvm_userspace_memory_region,
    KVM_MAX_CPUID_ENTRIES, KVM_PIT_SPEAKER_DUMMY,
};
#[cfg(feature = "kvm")]
use kvm_ioctls::{Kvm, VcpuExit, VcpuFd, VmFd};
#[cfg(feature = "kvm")]
use libc::{c_int, c_void, siginfo_t, EINTR};
#[cfg(feature = "kvm")]
use linux_loader::cmdline::Cmdline;
#[cfg(feature = "kvm")]
use linux_loader::configurator::linux::LinuxBootConfigurator;
#[cfg(feature = "kvm")]
use linux_loader::configurator::{BootConfigurator, BootParams};
#[cfg(feature = "kvm")]
use linux_loader::loader::bootparam::{boot_params, setup_header};
#[cfg(feature = "kvm")]
use linux_loader::loader::{load_cmdline, BzImage, KernelLoader};
#[cfg(feature = "kvm")]
use snapshot::{Architecture, BackingFileHeader, Manifest, BACKING_HDR_LEN, MEMORY_DATA_OFFSET};
#[cfg(feature = "kvm")]
use vm_memory::mmap::MmapRegion;
#[cfg(feature = "kvm")]
use vm_memory::{
    Address, Bytes, FileOffset, GuestAddress, GuestMemory, GuestMemoryMmap, GuestMemoryRegion,
    GuestRegionMmap, MemoryRegionAddress,
};
#[cfg(feature = "kvm")]
use vmm_sys_util::signal::{register_signal_handler, Killable};

/// KVM-backed hypervisor.
///
/// On platforms without `/dev/kvm` (non-Linux or the `kvm` feature disabled)
/// every method returns [`VmError::Unsupported`]. This lets the rest of the
/// workspace depend on the type unconditionally.
#[cfg(feature = "kvm")]
#[derive(Debug)]
pub struct KvmHypervisor {
    kvm: Kvm,
    inner: Mutex<Inner>,
    kick_signal: c_int,
    /// MSR indices to capture in a snapshot, queried once from the kernel.
    msr_indices: Arc<Vec<u32>>,
}

/// Non-KVM build of [`KvmHypervisor`]. All methods return
/// [`VmError::Unsupported`]; build with `--features kvm` on a Linux
/// host with `/dev/kvm` to enable the real backend.
#[cfg(not(feature = "kvm"))]
#[derive(Debug, Default)]
pub struct KvmHypervisor {
    _private: (),
}

#[cfg(feature = "kvm")]
#[derive(Debug, Default)]
struct Inner {
    vms: HashMap<VmId, KvmVm>,
    /// Captured snapshots, keyed by id → on-disk directory + metadata.
    snapshots: HashMap<SnapshotId, SnapshotEntry>,
}

/// A snapshot the hypervisor captured this session.
#[cfg(feature = "kvm")]
#[derive(Debug, Clone)]
struct SnapshotEntry {
    dir: PathBuf,
    meta: SnapshotMeta,
    network: Option<virtio_net_dev::NetDeviceSnapshot>,
    config: VmConfig,
}

#[cfg(feature = "kvm")]
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct NetworkSnapshot {
    net_backend: vm_core::NetBackendChoice,
    port_forwards: Vec<vm_core::PortForward>,
    device: virtio_net_dev::NetDeviceSnapshot,
}

#[cfg(feature = "kvm")]
const NETWORK_SNAPSHOT_FILE: &str = "network.json";

/// Rewrite a snapshot-sourced `VmConfig` into one safe to start a
/// fork from.
///
/// Called at the top of [`KvmHypervisor::restore`] (and exercised
/// directly by unit tests, which cannot bring up a real KVM VM).
///
/// Three independent concerns:
///
/// 1. **Fresh `sandbox_id`.** Each restore creates a new VM. Two
///    forks of one snapshot must not share the id, otherwise both
///    would target the same `nvt-<id>` TAP (second attach fails or
///    both drain one RX queue) and the same nft table — including
///    its bandwidth and per-tenant connection limits. Regenerated
///    only when the source carried an id (keeps the non-Tap path
///    unchanged).
/// 2. **Policy from the owning customer, not the snapshot.** A
///    serialized `GuestNetworkPolicy` from the snapshot may be
///    stale, or (for an import-from-another-tenant case) hostile.
///    Reset to default-deny here; the control plane re-applies the
///    customer's current policy to the host nft ruleset on its
///    side.
/// 3. **Port forwards get fresh host ports.** Existing behaviour,
///    kept — zeroing lets the hypervisor allocate.
pub fn rewrite_config_for_fork_restore(config: &mut vm_core::VmConfig) {
    for forward in &mut config.port_forwards {
        forward.host_port = 0;
    }
    if config.sandbox_id.is_some() {
        config.sandbox_id = Some(vm_core::host_netsetup::new_sandbox_id());
    }
    config.network_policy = vm_core::GuestNetworkPolicy::default();
}

/// G4 fork-entropy preflight (PR 429).
///
/// Refuses a fork restore when the caller asks for the post-fork
/// entropy seal (`VmConfig::require_fork_entropy_seal = true`, the
/// default) but the VM has no vsock channel to the guest-agent.
/// Same check for the userspace fork-hook gate
/// (`VmConfig::expect_fork_hook = true`), which also runs its wait
/// over vsock. Pure function, `/dev/kvm`-free so the rule is
/// unit-testable; `restore()` applies it before spawning the vCPU.
#[cfg(any(feature = "kvm", test))]
pub(crate) fn require_fork_entropy_seal_preflight(
    seal_required: bool,
    expect_fork_hook: bool,
    vsock_present: bool,
) -> vm_core::VmResult<()> {
    if seal_required && !vsock_present {
        return Err(vm_core::VmError::Backend(
            "vm-kvm: post-fork entropy seal required, but this \
             snapshot/VM has no vsock channel to the guest-agent \
             (VmConfig::vsock_cid is None). Set VmConfig::vsock_cid \
             to a non-zero CID so the host can reach the guest-agent \
             over vsock and swap /dev/urandom + fork_id on every \
             fork, or set VmConfig::require_fork_entropy_seal = false \
             to explicitly accept running tenant code without a fresh \
             CRNG (lab harnesses only; this is unsafe for \
             multi-tenant production)."
                .into(),
        ));
    }
    if expect_fork_hook && !vsock_present {
        return Err(vm_core::VmError::Backend(
            "vm-kvm: userspace fork-hook gate requested \
             (VmConfig::expect_fork_hook = true), but this snapshot/VM \
             has no vsock channel to the guest-agent \
             (VmConfig::vsock_cid is None). The gate's \
             WaitForForkHookDone RPC cannot be delivered without a \
             vsock backend. Set VmConfig::vsock_cid to a non-zero CID, \
             or set VmConfig::expect_fork_hook = false to explicitly \
             accept running tenant code without a userspace PRNG \
             reseed confirmation."
                .into(),
        ));
    }
    Ok(())
}
#[cfg(feature = "kvm")]
const VSOCK_SNAPSHOT_FILE: &str = "vsock.json";
#[cfg(feature = "kvm")]
const VM_CONFIG_FILE: &str = "vm-config.json";

#[cfg(feature = "kvm")]
fn hard_link_or_copy(src: &Path, dst: &Path) -> std::io::Result<()> {
    match std::fs::hard_link(src, dst) {
        Ok(()) => Ok(()),
        Err(link_error) => match std::fs::copy(src, dst) {
            Ok(_) => Ok(()),
            Err(copy_error) => Err(std::io::Error::new(
                copy_error.kind(),
                format!("hard link failed ({link_error}); copy fallback failed: {copy_error}"),
            )),
        },
    }
}

#[cfg(feature = "kvm")]
fn validate_platform(manifest: &Manifest) -> VmResult<()> {
    let arch = manifest
        .guest_architecture()
        .map_err(|e| VmError::Backend(format!("snapshot platform: {e}")))?;
    if arch != Architecture::X86_64 {
        return Err(VmError::Unsupported(
            "x86_64 KVM cannot restore a foreign snapshot architecture",
        ));
    }
    if manifest.vcpu_count != 1
        || manifest.page_size != PAGE_SIZE as u32
        || manifest.memory_bytes == 0
        || !manifest.memory_bytes.is_multiple_of(PAGE_SIZE)
        || manifest.memory_bytes > isize::MAX as u64
    {
        return Err(VmError::Unsupported(
            "incompatible x86_64 snapshot geometry",
        ));
    }
    Ok(())
}

#[cfg(feature = "kvm")]
fn open_snapshot_memory(dir: &Path, manifest: &Manifest) -> VmResult<File> {
    validate_platform(manifest)?;
    let mut backing = File::open(manifest.backing_file_path(dir))
        .map_err(|e| VmError::Backend(format!("vm-kvm: open memory backing: {e}")))?;
    let mut bytes = [0_u8; BACKING_HDR_LEN];
    backing
        .read_exact(&mut bytes)
        .map_err(|e| VmError::Backend(format!("vm-kvm: read memory header: {e}")))?;
    let header = BackingFileHeader::from_bytes(&bytes)
        .map_err(|e| VmError::Backend(format!("vm-kvm: invalid memory header: {e}")))?;
    if header.memory_bytes != manifest.memory_bytes || header.page_size != manifest.page_size {
        return Err(VmError::Backend(
            "vm-kvm: memory header disagrees with manifest".to_owned(),
        ));
    }
    let required_len = MEMORY_DATA_OFFSET
        .checked_add(manifest.memory_bytes)
        .ok_or_else(|| VmError::Backend("vm-kvm: backing length overflow".to_owned()))?;
    let actual_len = backing
        .metadata()
        .map_err(|e| VmError::Backend(format!("vm-kvm: memory metadata: {e}")))?
        .len();
    if actual_len < required_len {
        return Err(VmError::Backend(format!(
            "vm-kvm: memory backing is truncated (have {actual_len}, need {required_len})"
        )));
    }
    Ok(backing)
}

#[cfg(feature = "kvm")]
fn validate_adoptable_snapshot(dir: &Path, manifest: &Manifest) -> VmResult<()> {
    open_snapshot_memory(dir, manifest)?;
    vmstate::VcpuState::read_from_dir(dir)?;
    vmstate::MachineState::read_from_dir(dir)?;
    Ok(())
}

#[cfg(feature = "kvm")]
#[derive(Debug)]
struct KvmVm {
    config: VmConfig,
    state: VmState,
    runtime: KvmVmRuntime,
    vcpu: Option<KvmVcpuThread>,
    last_run_error: Option<String>,
}

#[cfg(feature = "kvm")]
#[derive(Debug)]
struct KvmVmRuntime {
    vm_fd: Arc<VmFd>,
    boot_plan: KvmBootPlan,
    entry_point: GuestAddress,
    serial_output: Arc<Mutex<Vec<u8>>>,
    /// When `true`, the vCPU starts in 16-bit real mode at
    /// `CS:IP = 0000:0000`. Used by [`VmConfig::flat_binary`].
    /// `false` selects the existing protected-mode Linux boot path.
    real_mode: bool,
    /// virtio-MMIO vsock device, present when `VmConfig.vsock_cid` is
    /// set. Shared with the vCPU thread, which routes MMIO exits in
    /// the device's register window into it and injects the device
    /// IRQ when the device completes virtqueue buffers. `None` = no
    /// vsock device.
    vsock: Option<VsockBackend>,
    /// virtio-MMIO network device. Always present in sub-PR #C
    /// commit 3 onward: every KVM-backed VM gets a virtio-net device
    /// so Spring Boot / Petclinic in-guest workloads can speak TCP.
    /// Which transport sits behind it (mock vs smoltcp) is picked
    /// at `create_vm` time from [`vm_core::VmConfig::net_backend`].
    /// The vCPU thread routes MMIO exits in
    /// `NET_MMIO_BASE..+NET_MMIO_SIZE` into it (register-level reads
    /// and writes); QueueNotify kicks drain into the chosen backend.
    net: Option<virtio_net_dev::NetBackend>,
    /// Live handle to the smoltcp backend when
    /// [`NetBackendChoice::Smoltcp`] was selected and the KVM crate
    /// was built with the `virtio-net-smoltcp` feature. Exposed via
    /// [`KvmHypervisor::net_smoltcp_backend`] so callers can attach
    /// a `virtio_net::TcpProxy` to bridge external TCP connections
    /// into the guest.
    #[cfg(feature = "virtio-net-smoltcp")]
    net_smoltcp: Option<std::sync::Arc<virtio_net::SmoltcpBackend>>,
    /// Owner of the host-RX wake background thread spawned by
    /// [`NetBackend::with_smoltcp_backend`]. The thread consumes the
    /// smoltcp `RxWaker` events (SYNs / reply frames queued by
    /// host-side code that the guest hasn't explicitly asked for
    /// yet) and drains the guest-RX virtqueue on its behalf. Held
    /// here as an `Arc` so dropping the runtime shuts the thread
    /// down cleanly; see [`NetWakeDriver::drop`] for the exit
    /// protocol. Field is read only via its `Drop` impl, hence the
    /// `#[allow(dead_code)]` hint.
    #[cfg(feature = "virtio-net-smoltcp")]
    #[allow(dead_code)]
    net_wake_driver: Option<std::sync::Arc<virtio_net_dev::NetWakeDriver>>,
    /// Production host-side TCP proxies owned by the VM runtime. Their stop
    /// flags and listener threads are tied to VM lifecycle.
    #[cfg(feature = "virtio-net-smoltcp")]
    port_proxies: Vec<PortProxy>,
}

#[cfg(all(feature = "kvm", feature = "virtio-net-smoltcp"))]
#[derive(Debug)]
struct PortProxy {
    endpoint: VmEndpoint,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

#[cfg(all(feature = "kvm", feature = "virtio-net-smoltcp"))]
impl Drop for PortProxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            if std::thread::current().id() == thread.thread().id() {
                return;
            }
            if let Err(error) = thread.join() {
                eprintln!("vm-kvm: virtio-net proxy thread panicked: {error:?}");
            }
        }
    }
}

/// The host side of the virtio-vsock device, shared between the
/// hypervisor (which inspects status / drives the host stream API)
/// and the vCPU thread (which services MMIO exits and injects IRQs).
///
/// Cloning is cheap: the device sits behind an `Arc<Mutex<_>>`, the
/// guest memory handle shares its mappings, and the `VmFd` is shared
/// for `set_irq_line`.
#[cfg(feature = "kvm")]
#[derive(Debug, Clone)]
struct VsockBackend {
    device: Arc<Mutex<virtio_vsock::VsockDevice>>,
    guest_mem: GuestMemoryMmap,
    vm_fd: Arc<VmFd>,
    irq: u32,
    /// Held across every RPC's request → matching-response exchange.
    /// The vsock wire format reuses `RequestId(1)` for every call,
    /// and `drain_inbound` returns whatever bytes have accumulated
    /// since the last drain — so two concurrent callers
    /// (`exec_in_guest` + `write_file`, say) would deadlock or
    /// cross-decode each other's frames without this gate. Streaming
    /// exec holds the gate for the lifetime of the stream by design;
    /// proper request-id demuxing is the longer-term fix.
    ///
    /// Implemented as an `AtomicBool` rather than `Mutex<()>` because
    /// streaming exec needs an *owned* guard outliving the borrow
    /// of `&backend` — see [`RpcGuard`].
    rpc_in_flight: Arc<std::sync::atomic::AtomicBool>,
    /// Monotonic "something changed" tick bumped every time a device
    /// cycle completes (inbound bytes landed or the agent connected).
    /// RPC drain / connect loops snapshot the tick, check their own
    /// predicate, and park on the condvar until the tick advances or
    /// their deadline fires — replacing the previous 20 ms / 50 ms
    /// `thread::sleep` poll loops.
    event: Arc<(Mutex<u64>, Condvar)>,
}

#[cfg(feature = "kvm")]
impl VsockBackend {
    /// Snapshot the event tick. Pair with [`wait_for_event`] to park
    /// a reader until a device cycle advances it, without missing the
    /// edge that might have landed between the check and the wait.
    fn event_tick(&self) -> u64 {
        *self
            .event
            .0
            .lock()
            .expect("vm-kvm: vsock event mutex poisoned")
    }

    /// Park the caller until the event tick advances past `since`, or
    /// `timeout` expires. Returns the tick observed on wake. A spurious
    /// return with the same tick is possible (treat it like a timeout
    /// — the caller re-checks its own predicate).
    fn wait_for_event(&self, since: u64, timeout: std::time::Duration) -> u64 {
        let g = self
            .event
            .0
            .lock()
            .expect("vm-kvm: vsock event mutex poisoned");
        let (g, _) = self
            .event
            .1
            .wait_timeout_while(g, timeout, |tick| *tick == since)
            .expect("vm-kvm: vsock event mutex poisoned");
        *g
    }

    /// Bump the tick and wake every parked RPC reader. Called after a
    /// device cycle (`VsockDevice::process`) that may have completed a
    /// buffer the host cares about — queue kick from the guest,
    /// host-side send, pending TRANSPORT_RESET delivery, etc.
    fn signal_event(&self) {
        let mut g = self
            .event
            .0
            .lock()
            .expect("vm-kvm: vsock event mutex poisoned");
        *g = g.wrapping_add(1);
        self.event.1.notify_all();
    }
}

/// Owned guard for the per-vsock RPC gate. Spin-polls
/// [`VsockBackend::rpc_in_flight`] to claim exclusive access; releases
/// on `Drop`. The spin uses `std::thread::sleep` (5 ms) rather than a
/// real condvar because RPCs are short-lived in practice and we'd
/// already be polling `drain_inbound` on a similar cadence.
#[cfg(feature = "kvm")]
#[derive(Debug)]
struct RpcGuard {
    flag: Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(feature = "kvm")]
impl RpcGuard {
    fn acquire(backend: &VsockBackend) -> Self {
        use std::sync::atomic::Ordering;
        while backend
            .rpc_in_flight
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Self {
            flag: Arc::clone(&backend.rpc_in_flight),
        }
    }
}

#[cfg(feature = "kvm")]
impl Drop for RpcGuard {
    fn drop(&mut self) {
        self.flag.store(false, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(feature = "kvm")]
impl VsockBackend {
    /// If `addr` is within the device's MMIO register window, return the
    /// register offset; otherwise `None`.
    fn window_offset(&self, addr: u64) -> Option<u64> {
        let offset = addr.checked_sub(VSOCK_MMIO_BASE)?;
        (offset < VSOCK_MMIO_SIZE).then_some(offset)
    }

    fn lock_device(&self) -> std::sync::MutexGuard<'_, virtio_vsock::VsockDevice> {
        self.device
            .lock()
            .expect("vm-kvm: vsock device mutex poisoned")
    }

    /// Service a guest MMIO read from the register window into `data`.
    fn read(&self, offset: u64, data: &mut [u8]) {
        let val = self.lock_device().mmio_read(offset, data.len());
        let bytes = val.to_le_bytes();
        for (i, slot) in data.iter_mut().enumerate() {
            *slot = bytes.get(i).copied().unwrap_or(0);
        }
    }

    /// Service a guest MMIO write to the register window. A write that
    /// kicks a virtqueue (`QueueNotify`) drives one device cycle; if that
    /// completes buffers, inject the device IRQ.
    fn write(&self, offset: u64, data: &[u8]) -> VmResult<()> {
        let mut buf = [0u8; 8];
        for (i, b) in data.iter().take(buf.len()).enumerate() {
            buf[i] = *b;
        }
        let value = u64::from_le_bytes(buf);

        let mut device = self.lock_device();
        let notified = device.mmio_write(offset, data.len(), value);
        if notified.is_none() {
            return Ok(());
        }
        // The guest kicked a queue — run the device against guest memory.
        let mem = GuestRamMem(&self.guest_mem);
        let outcome = device.process(&mem);
        drop(device);
        match outcome {
            Ok(true) => {
                // A buffer completed on at least one ring: wake any
                // parked RPC reader and inject the IRQ.
                self.signal_event();
                self.pulse_irq()?;
            }
            Ok(false) => {
                // Even a "no buffer completed" cycle may have latched
                // state the RPC reader cares about (agent connection
                // transitioning to established, for example — the
                // connection handshake goes through the control queue
                // without producing a payload buffer). Bumping the
                // tick here is cheap and keeps the `wait_for_event`
                // path tight.
                self.signal_event();
            }
            Err(e) => eprintln!("vm-kvm: vsock device process error: {e}"),
        }
        Ok(())
    }

    /// The id of the guest agent's connection once it has connected, or
    /// `None` if no connection is established yet.
    fn established_connection(&self) -> Option<virtio_vsock::ConnectionId> {
        self.lock_device().established_connection()
    }

    /// Frame already-encoded `bytes` to the guest on `conn`, then run a
    /// device cycle so the data lands in the guest's rx ring and inject
    /// the IRQ if any buffer completed.
    fn host_send(&self, conn: virtio_vsock::ConnectionId, bytes: &[u8]) -> VmResult<()> {
        let mut device = self.lock_device();
        if !device.send(conn, bytes) {
            return Err(VmError::Backend(
                "vm-kvm: vsock send on a non-established connection".into(),
            ));
        }
        let mem = GuestRamMem(&self.guest_mem);
        let completed = device
            .process(&mem)
            .map_err(|e| VmError::Backend(format!("vm-kvm: vsock process during send: {e}")))?;
        drop(device);
        if completed {
            self.signal_event();
            self.pulse_irq()?;
        }
        Ok(())
    }

    /// Append any guest→host stream payloads received so far to `buf`.
    /// The vCPU thread fills the inbound queue as the guest sends; this
    /// drains it. Returns the number of bytes appended.
    fn drain_inbound(&self, buf: &mut Vec<u8>) -> usize {
        let mut device = self.lock_device();
        let before = buf.len();
        while let Some((_conn, data)) = device.recv() {
            buf.extend_from_slice(&data);
        }
        buf.len() - before
    }

    /// Inject an edge on the device's IRQ line. GSI 5 is a legacy ISA
    /// line on the in-kernel PIC (edge-triggered), so raise-then-lower
    /// delivers one interrupt; the guest's ISR reads `InterruptStatus`,
    /// drains the used rings, and writes `InterruptACK`.
    fn pulse_irq(&self) -> VmResult<()> {
        self.vm_fd
            .set_irq_line(self.irq, true)
            .map_err(|e| VmError::Backend(format!("assert vsock IRQ {}: {e}", self.irq)))?;
        self.vm_fd
            .set_irq_line(self.irq, false)
            .map_err(|e| VmError::Backend(format!("deassert vsock IRQ {}: {e}", self.irq)))?;
        Ok(())
    }
}

/// Drive one host→guest exec RPC over the vsock device: wait for the
/// agent to connect, send a one-shot `Exec` request, and read back the
/// `ExecResult`.
///
/// Runs on the caller's thread (not the vCPU thread). The vCPU thread
/// fills the inbound queue as the guest agent replies; we poll it.
/// `VsockBackend::rpc_lock` is held across the whole exchange so
/// concurrent RPC calls don't cross-decode each other's frames (the
/// wire format still uses `RequestId(1)` for everything — see the
/// field docs).
#[cfg(feature = "kvm")]
fn exec_over_vsock(backend: &VsockBackend, req: GuestExecRequest) -> VmResult<GuestExecResult> {
    use std::time::{Duration, Instant};

    let _rpc_guard = RpcGuard::acquire(backend);

    // 1. Wait for the guest agent to connect out to our listener.
    let connect_deadline = Instant::now() + Duration::from_secs(15);
    let conn = loop {
        let tick = backend.event_tick();
        if let Some(c) = backend.established_connection() {
            break c;
        }
        let remaining = connect_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(VmError::Backend(
                "vm-kvm: guest agent did not connect over vsock within 15s".into(),
            ));
        }
        backend.wait_for_event(tick, remaining.min(Duration::from_millis(250)));
    };

    // 2. Encode and send the one-shot Exec request.
    let request = proto::Request {
        version: proto::PROTOCOL_VERSION,
        id: proto::RequestId(1),
        body: proto::RequestBody::Exec {
            program: req.program,
            args: req.args,
            cwd: req.cwd,
            env: req.env,
            timeout_ms: req.timeout_ms,
        },
    };
    let mut frame = Vec::new();
    proto::frame::encode_request(&request, &mut frame)
        .map_err(|e| VmError::Backend(format!("vm-kvm: encode exec request: {e}")))?;
    backend.host_send(conn, &frame)?;

    // 3. Reassemble and decode the response. A one-shot Exec yields a
    //    single Response frame, possibly split across several rx packets.
    let reply_timeout = req
        .timeout_ms
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_secs(30))
        // Allow headroom over the guest-side timeout for transport latency.
        .saturating_add(Duration::from_secs(5));
    let reply_deadline = Instant::now() + reply_timeout;
    let mut buf = Vec::new();
    loop {
        let tick = backend.event_tick();
        backend.drain_inbound(&mut buf);
        match proto::frame::decode_response(&buf) {
            Ok((resp, _consumed)) => return response_to_exec_result(resp),
            Err(e) if e.is_incomplete() => {
                let remaining = reply_deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(VmError::Backend(
                        "vm-kvm: timed out waiting for the agent's exec response".into(),
                    ));
                }
                backend.wait_for_event(tick, remaining.min(Duration::from_millis(250)));
            }
            Err(e) => {
                return Err(VmError::Backend(format!(
                    "vm-kvm: decode exec response: {e}"
                )))
            }
        }
    }
}

/// Map the agent's `Response` to a [`GuestExecResult`], surfacing an
/// `RpcError` or an unexpected response body as a backend error.
#[cfg(feature = "kvm")]
fn response_to_exec_result(resp: proto::Response) -> VmResult<GuestExecResult> {
    match resp.result {
        Ok(proto::ResponseBody::ExecResult {
            exit_code,
            signal,
            stdout,
            stderr,
            duration_ms,
        }) => Ok(GuestExecResult {
            exit_code,
            signal,
            stdout,
            stderr,
            duration_ms,
        }),
        Ok(other) => Err(VmError::Backend(format!(
            "vm-kvm: unexpected exec response body: {other:?}"
        ))),
        Err(rpc) => Err(VmError::Backend(format!(
            "vm-kvm: agent exec error [{:?}]: {}",
            rpc.code, rpc.message
        ))),
    }
}

/// Send one [`proto::Request`] over vsock and wait for the matching
/// single [`proto::Response`] frame. Mirrors the connect-send-receive
/// dance in [`exec_over_vsock`] but for fixed-shape RPCs (WriteFile /
/// ReadFile) where the timeout is the call's wall-clock budget rather
/// than a guest-side process deadline.
///
/// `VsockBackend::rpc_lock` serializes the request → matching-response
/// window so concurrent RPC callers don't interleave on the shared
/// inbound buffer (the wire format reuses `RequestId(1)` for every
/// call — see the field docs).
#[cfg(feature = "kvm")]
fn rpc_oneshot(
    backend: &VsockBackend,
    body: proto::RequestBody,
    timeout: std::time::Duration,
) -> VmResult<proto::ResponseBody> {
    use std::time::{Duration, Instant};

    let _rpc_guard = RpcGuard::acquire(backend);

    let connect_deadline = Instant::now() + Duration::from_secs(15);
    let conn = loop {
        // Snapshot before the check so a device cycle that lands
        // between the check and the park still wakes us.
        let tick = backend.event_tick();
        if let Some(c) = backend.established_connection() {
            break c;
        }
        let remaining = connect_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(VmError::Backend(
                "vm-kvm: guest agent did not connect over vsock within 15s".into(),
            ));
        }
        // Cap the park slice so a lost/missed signal cannot leave us
        // sleeping past the deadline. 250 ms is large enough that a
        // steady-state wait is driven by `signal_event`, not by the
        // slice, and small enough that a lost edge costs at most
        // 250 ms rather than 15 s.
        backend.wait_for_event(tick, remaining.min(Duration::from_millis(250)));
    };

    let request = proto::Request {
        version: proto::PROTOCOL_VERSION,
        id: proto::RequestId(1),
        body,
    };
    let mut frame = Vec::new();
    proto::frame::encode_request(&request, &mut frame)
        .map_err(|e| VmError::Backend(format!("vm-kvm: encode rpc request: {e}")))?;
    backend.host_send(conn, &frame)?;

    let reply_deadline = Instant::now() + timeout;
    let mut buf = Vec::new();
    loop {
        let tick = backend.event_tick();
        backend.drain_inbound(&mut buf);
        match proto::frame::decode_response(&buf) {
            Ok((resp, _consumed)) => return rpc_response_body(resp),
            Err(e) if e.is_incomplete() => {
                let remaining = reply_deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(VmError::Backend(
                        "vm-kvm: timed out waiting for the agent's rpc response".into(),
                    ));
                }
                backend.wait_for_event(tick, remaining.min(Duration::from_millis(250)));
            }
            Err(e) => {
                return Err(VmError::Backend(format!(
                    "vm-kvm: decode rpc response: {e}"
                )))
            }
        }
    }
}

/// Lift a [`proto::Response`] into its body, surfacing any guest-side
/// `RpcError` as a `VmError::Backend` whose `String` payload contains
/// both the `proto::ErrorCode` debug-print and the human message
/// (`[Io]: write …: ENOSPC`-style). The error code is **not** carried
/// as a structured field — `VmError::Backend` is just a `String`
/// today — so callers that need to branch on it have to inspect the
/// formatted text. A structured error variant can land later if a
/// caller actually needs reliable matching.
#[cfg(feature = "kvm")]
fn rpc_response_body(resp: proto::Response) -> VmResult<proto::ResponseBody> {
    match resp.result {
        Ok(body) => Ok(body),
        Err(rpc) => Err(VmError::Backend(format!(
            "vm-kvm: agent rpc error [{:?}]: {}",
            rpc.code, rpc.message
        ))),
    }
}

/// Mix fresh host entropy into the guest's kernel RNG pool and
/// announce a new per-fork identifier to the guest-agent. Call this
/// once per restored snapshot, after the vCPU thread is spawned and
/// the guest-agent has had a chance to connect out over vsock (the
/// RPC's own 15s connect timeout covers typical boot). The RPCs mix
/// in fresh bytes before userspace has had meaningful opportunity to
/// consume predictable entropy — "before the first long-lived
/// `/dev/urandom` read", not "before the vCPU runs".
///
/// Returns the number of entropy bytes the guest acknowledged mixing
/// when both RPCs land. When the guest-agent has not connected over
/// vsock within the RPC's own timeout (15s), the underlying
/// `rpc_oneshot` surfaces a `VmError::Backend` — the caller decides
/// whether to treat that as fatal for the restore.
/// See `docs/fork-entropy-design.md` for the full G4 design.
#[cfg(feature = "kvm")]
fn post_fork_reseed(backend: &VsockBackend, fork_id: &str) -> VmResult<u64> {
    use std::time::Duration;

    let mut timing = timing::Timing::start("reseed");
    let mut seed = [0u8; 32];
    read_host_entropy(&mut seed)?;
    timing.mark("entropy_read");

    let body = rpc_oneshot(
        backend,
        proto::RequestBody::ReseedEntropy {
            seed: seed.to_vec(),
        },
        Duration::from_secs(5),
    )?;
    timing.mark("reseed_rpc");
    let expected = seed.len() as u64;
    let notify = fork_notification(body, expected, fork_id)?;
    let body = rpc_oneshot(backend, notify, Duration::from_secs(5))?;
    match body {
        proto::ResponseBody::ForkNotified => {
            timing.mark("notify_fork_rpc");
            timing.finish();
            Ok(expected)
        }
        other => Err(VmError::Backend(format!(
            "vm-kvm: unexpected notify_fork response: {other:?}"
        ))),
    }
}

#[cfg(feature = "kvm")]
fn fork_notification(
    body: proto::ResponseBody,
    expected: u64,
    id: &str,
) -> VmResult<proto::RequestBody> {
    use proto::{RequestBody, ResponseBody};
    let (bytes, needs_clock) = match body {
        ResponseBody::EntropyMixed { bytes } => (bytes, false),
        ResponseBody::EntropyMixedNeedsClock { bytes } => (bytes, true),
        other => {
            return Err(VmError::Backend(format!(
                "vm-kvm: unexpected reseed_entropy response: {other:?}"
            )))
        }
    };
    if bytes != expected {
        return Err(VmError::Backend(format!(
            "vm-kvm: reseed_entropy mixed {bytes} bytes but sent {expected}"
        )));
    }
    let fork_id = id.to_string();
    if !needs_clock {
        return Ok(RequestBody::NotifyFork { fork_id });
    }
    let unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| VmError::Backend(format!("host wall clock: {e}")))?
        .as_millis()
        .try_into()
        .map_err(|_| VmError::Backend("host time overflow".into()))?;
    Ok(RequestBody::NotifyForkAt { fork_id, unix_ms })
}

/// Block on the guest-agent until the userspace fork hook has
/// written its "reseed done" ack for `fork_id`, or until
/// `timeout` elapses. Returns the number of bytes in the reply
/// payload (zero for `ForkHookDone`, kept for symmetry with
/// [`post_fork_reseed`]).
///
/// See `docs/fork-entropy-design.md` §7 for the full gate design
/// and `RequestBody::WaitForForkHookDone` for the on-wire shape.
/// The host passes `timeout` as the agent's `timeout_ms` and waits
/// an extra 500 ms on its own RPC read, so the agent's reply
/// (success or `Timeout` RpcError) arrives before the host-side
/// deadline fires. The agent caps `timeout_ms` at 60 s internally,
/// so for very long host timeouts the agent's own timeout fires
/// first, surfaces here, and `restore()` fails closed.
#[cfg(feature = "kvm")]
fn wait_for_fork_hook(
    backend: &VsockBackend,
    fork_id: &str,
    timeout: std::time::Duration,
) -> VmResult<()> {
    use std::time::Duration;

    // Host-side RPC timeout sits a little past the agent's
    // deadline, so the agent's own reply (success or Timeout
    // RpcError) arrives before the host-side read deadline
    // fires. `saturating_add` to defeat a pathological
    // Duration::MAX in `fork_hook_timeout`.
    let host_timeout = timeout.saturating_add(Duration::from_millis(500));
    let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);

    let body = rpc_oneshot(
        backend,
        proto::RequestBody::WaitForForkHookDone {
            fork_id: fork_id.to_string(),
            timeout_ms,
        },
        host_timeout,
    )?;
    match body {
        proto::ResponseBody::ForkHookDone => Ok(()),
        other => Err(VmError::Backend(format!(
            "vm-kvm: unexpected wait_for_fork_hook_done response: {other:?}"
        ))),
    }
}

/// A new fleet worker starts its own VmId counter. Never use that counter
/// as an acknowledgment token, especially when snapshotting a restored VM.
#[cfg(feature = "kvm")]
fn new_fork_id() -> VmResult<String> {
    let mut bytes = [0u8; 16];
    read_host_entropy(&mut bytes)?;
    Ok(format!("nanovm-fork-{:032x}", u128::from_be_bytes(bytes)))
}

/// Read N bytes from host `/dev/urandom`. Uses the file interface
/// rather than `getrandom(2)` to avoid pulling in a new dependency —
/// `/dev/urandom` has been non-blocking since Linux 1.3.30 and is
/// always available in our KVM-host build.
#[cfg(feature = "kvm")]
fn read_host_entropy(buf: &mut [u8]) -> VmResult<()> {
    use std::io::Read as _;
    let mut file = std::fs::File::open("/dev/urandom")
        .map_err(|e| VmError::Backend(format!("vm-kvm: open /dev/urandom: {e}")))?;
    file.read_exact(buf)
        .map_err(|e| VmError::Backend(format!("vm-kvm: read /dev/urandom: {e}")))
}

/// Streaming exec over vsock: drives a guest `ExecStart` and yields
/// [`vm_core::ExecFrame`]s as the agent's response frames arrive.
///
/// One [`KvmExecStream`] is one logical exec. The stream is fed by
/// polling the shared [`VsockBackend`]: each `next_frame` call drains
/// any newly-buffered vsock bytes, tries to decode a response, and
/// either yields an `ExecFrame` or sleeps and retries.
///
/// Cancellation note: dropping the stream stops further polling but
/// does NOT kill the guest-side child. That requires sending a
/// `RequestBody::Signal` over the same vsock (out of scope for v1 —
/// the SSE handler in the control plane doesn't surface client
/// disconnect to the stream yet).
#[cfg(feature = "kvm")]
struct KvmExecStream {
    backend: VsockBackend,
    buf: Vec<u8>,
    /// Set once we've yielded the terminal `ExecExited` frame so
    /// further `next_frame` calls return `Ok(None)` instead of
    /// blocking on a guest that's already done talking.
    done: bool,
    /// Held for the lifetime of the stream so no other RPC can
    /// interleave with the ExecOutput/ExecExited frames the agent
    /// is sending us. Released when the stream is dropped.
    _rpc_guard: RpcGuard,
}

#[cfg(feature = "kvm")]
impl std::fmt::Debug for KvmExecStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KvmExecStream")
            .field("buf_len", &self.buf.len())
            .field("done", &self.done)
            .finish()
    }
}

#[cfg(feature = "kvm")]
impl vm_core::ExecStream for KvmExecStream {
    fn next_frame(&mut self) -> VmResult<Option<vm_core::ExecFrame>> {
        use std::time::Duration;
        if self.done {
            return Ok(None);
        }
        loop {
            // Try to peel off one complete frame from whatever bytes
            // we already buffered.
            match proto::frame::decode_response(&self.buf) {
                Ok((resp, consumed)) => {
                    self.buf.drain(..consumed);
                    match resp.result {
                        Ok(proto::ResponseBody::ExecStarted { .. }) => {
                            // First frame of a stream — confirms the
                            // child spawned. We don't surface a pid to
                            // the trait, so keep going.
                            continue;
                        }
                        Ok(proto::ResponseBody::ExecOutput { stream, data, .. }) => {
                            let frame = match stream {
                                proto::StdStream::Stdout => vm_core::ExecFrame::Stdout(data),
                                proto::StdStream::Stderr => vm_core::ExecFrame::Stderr(data),
                            };
                            return Ok(Some(frame));
                        }
                        Ok(proto::ResponseBody::ExecExited {
                            exit_code,
                            signal,
                            duration_ms,
                            ..
                        }) => {
                            self.done = true;
                            return Ok(Some(vm_core::ExecFrame::Exit {
                                exit_code,
                                signal,
                                duration_ms,
                            }));
                        }
                        Ok(other) => {
                            // Anything else (Pong, Written, …) means
                            // we got crossed wires with another RPC.
                            // Mark done so we don't keep spinning.
                            self.done = true;
                            return Err(VmError::Backend(format!(
                                "vm-kvm: unexpected response on exec stream: {other:?}"
                            )));
                        }
                        Err(rpc) => {
                            self.done = true;
                            return Err(VmError::Backend(format!(
                                "vm-kvm: agent exec_stream error [{:?}]: {}",
                                rpc.code, rpc.message
                            )));
                        }
                    }
                }
                Err(e) if e.is_incomplete() => {
                    // Need more bytes — drain whatever the vCPU
                    // thread has pushed, then park until it signals
                    // more inbound data (or 250 ms, whichever first,
                    // in case an edge was lost).
                    let tick = self.backend.event_tick();
                    self.backend.drain_inbound(&mut self.buf);
                    self.backend
                        .wait_for_event(tick, Duration::from_millis(250));
                }
                Err(e) => {
                    self.done = true;
                    return Err(VmError::Backend(format!(
                        "vm-kvm: decode exec stream frame: {e}"
                    )));
                }
            }
        }
    }
}

/// Send a streaming `ExecStart` over vsock and return a
/// [`KvmExecStream`] that yields frames as they arrive. Mirrors the
/// connect-encode-send opening of [`exec_over_vsock`]; the streaming
/// reply loop lives in `KvmExecStream::next_frame`.
#[cfg(feature = "kvm")]
fn exec_stream_over_vsock(
    backend: &VsockBackend,
    req: GuestExecRequest,
) -> VmResult<Box<dyn vm_core::ExecStream>> {
    use std::time::{Duration, Instant};

    let rpc_guard = RpcGuard::acquire(backend);

    let connect_deadline = Instant::now() + Duration::from_secs(15);
    let conn = loop {
        let tick = backend.event_tick();
        if let Some(c) = backend.established_connection() {
            break c;
        }
        let remaining = connect_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(VmError::Backend(
                "vm-kvm: guest agent did not connect over vsock within 15s".into(),
            ));
        }
        backend.wait_for_event(tick, remaining.min(Duration::from_millis(250)));
    };

    // `ExecStart` doesn't carry timeout_ms — the agent treats the
    // child as long-running by design. If a caller-supplied
    // `timeout_ms` becomes important later we'd add a host-side
    // deadline in `KvmExecStream::next_frame`.
    let _ = req.timeout_ms;
    let request = proto::Request {
        version: proto::PROTOCOL_VERSION,
        id: proto::RequestId(1),
        body: proto::RequestBody::ExecStart {
            program: req.program,
            args: req.args,
            cwd: req.cwd,
            env: req.env,
        },
    };
    let mut frame = Vec::new();
    proto::frame::encode_request(&request, &mut frame)
        .map_err(|e| VmError::Backend(format!("vm-kvm: encode exec_start: {e}")))?;
    backend.host_send(conn, &frame)?;

    Ok(Box::new(KvmExecStream {
        backend: backend.clone(),
        buf: Vec::new(),
        done: false,
        _rpc_guard: rpc_guard,
    }))
}

/// Adapts `vm-memory`'s guest RAM to the virtqueue layer's [`GuestRam`]
/// trait. A newtype is required because both the trait and
/// `GuestMemoryMmap` are foreign to this crate (orphan rule).
#[cfg(feature = "kvm")]
struct GuestRamMem<'a>(&'a GuestMemoryMmap);

#[cfg(feature = "kvm")]
impl virtio_vsock::GuestRam for GuestRamMem<'_> {
    fn read_at(&self, gpa: u64, buf: &mut [u8]) -> Result<(), virtio_vsock::QueueError> {
        self.0.read_slice(buf, GuestAddress(gpa)).map_err(|_| {
            virtio_vsock::QueueError::OutOfBounds {
                gpa,
                len: buf.len(),
            }
        })
    }

    fn write_at(&self, gpa: u64, buf: &[u8]) -> Result<(), virtio_vsock::QueueError> {
        self.0.write_slice(buf, GuestAddress(gpa)).map_err(|_| {
            virtio_vsock::QueueError::OutOfBounds {
                gpa,
                len: buf.len(),
            }
        })
    }
}

#[cfg(feature = "kvm")]
#[derive(Debug)]
struct KvmVcpuThread {
    control: Arc<VcpuControl>,
    handle: JoinHandle<VmResult<()>>,
}

/// Coordination channel between the hypervisor and a running vCPU thread.
///
/// `stop` and `pause` are polled by the loop; a kick signal (`SIGRTMIN`)
/// breaks the vCPU out of a blocking `KVM_RUN` so it notices a flag
/// promptly. On a pause request the thread captures its own [`VcpuState`]
/// (only it owns the `VcpuFd`) into `slot`, signals `cvar`, and parks until
/// the controller takes the state and sets `resume`.
#[cfg(feature = "kvm")]
#[derive(Debug, Default)]
struct VcpuControl {
    stop: AtomicBool,
    pause: AtomicBool,
    slot: Mutex<PauseSlot>,
    cvar: Condvar,
    /// Diagnostics for the fail-closed restore path. `vm_entries`
    /// counts KVM_RUN entries; `last_exit_kind` is a small integer
    /// recording the most recent VcpuExit variant (see the match
    /// arms in `run_vcpu_loop`). Both are updated lock-free so a
    /// stalled vCPU does not stop the host reading them.
    vm_entries: AtomicU64,
    last_exit_kind: AtomicU32,
}

/// The pause hand-off slot guarded by [`VcpuControl::slot`].
#[cfg(feature = "kvm")]
#[derive(Debug, Default)]
struct PauseSlot {
    /// Set by the vCPU thread once parked: `Ok(state)` or `Err(msg)` if the
    /// capture ioctls failed. The controller `take()`s it.
    captured: Option<Result<vmstate::VcpuState, String>>,
    /// `true` while the thread is parked in the pause wait loop.
    parked: bool,
    /// Set by the controller to release a parked thread.
    resume: bool,
}

impl KvmHypervisor {
    /// Construct a new KVM hypervisor handle.
    ///
    /// When `NANOVM_SECCOMP=1` is set, also installs the default
    /// deny-list seccomp-BPF filter
    /// ([`seccomp::install_default_filter`]) before opening
    /// `/dev/kvm`. Install happens *first* so any KVM ioctl that
    /// would somehow land on a denied syscall trips the sandbox at
    /// startup instead of under load. (The filter is a deny-list,
    /// not an allow-list — see the module docs.)
    ///
    /// When `NANOVM_VMM_MEMORY_LIMIT_MIB` or
    /// `NANOVM_VMM_CPU_QUOTA_PCT` is set, the VMM process is moved
    /// into a fresh cgroup v2 child with the requested cap applied
    /// (see [`cgroups::install_default_limits`]). The cgroup attach
    /// happens *after* seccomp so a syscall-deny violation during
    /// attach kills the VMM rather than partially-applying a cap.
    #[cfg(feature = "kvm")]
    pub fn new() -> VmResult<Self> {
        if seccomp::env_opts_in() {
            seccomp::install_default_filter_v2(seccomp::env_strict_opts_in())?;
        }
        if cgroups::env_opts_in() {
            cgroups::install_default_limits()?;
        }
        let kvm = KvmBootPlan::open_kvm()?;
        let msr_indices = Arc::new(vmstate::snapshotable_msr_indices(&kvm)?);
        Ok(Self {
            kvm,
            inner: Mutex::new(Inner::default()),
            kick_signal: vcpu_kick_signal()?,
            msr_indices,
        })
    }

    /// Construct a non-KVM build handle; all methods return
    /// [`VmError::Unsupported`].
    #[cfg(not(feature = "kvm"))]
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot the bytes the guest has emitted to the serial port
    /// (COM1, `0x3f8`) so far. Returns an empty `Vec` if the VM has
    /// not written anything; returns [`VmError::UnknownVm`] if `id`
    /// is not tracked. Used by tests / integration harnesses that
    /// need to assert what the guest produced.
    #[cfg(feature = "kvm")]
    pub fn serial_output(&self, id: VmId) -> VmResult<Vec<u8>> {
        let inner = self.lock_inner()?;
        let vm = inner.vms.get(&id).ok_or(VmError::UnknownVm(id))?;
        let buf = vm
            .runtime
            .serial_output
            .lock()
            .map_err(|_| VmError::Backend("vm-kvm: serial output mutex poisoned".into()))?;
        Ok(buf.clone())
    }

    /// Non-KVM build: returns [`VmError::Unsupported`].
    #[cfg(not(feature = "kvm"))]
    pub fn serial_output(&self, _id: VmId) -> VmResult<Vec<u8>> {
        Err(VmError::Unsupported(
            "vm-kvm: serial_output requires the `kvm` feature",
        ))
    }

    /// The reason the VM's vCPU thread last terminated, if it has.
    /// `None` while still running or never started; `Some("")` after
    /// a clean `HLT`; `Some(msg)` carrying the diagnostic (e.g. a
    /// triple-fault register dump) when the vCPU stopped abnormally.
    /// Used by tests / triage to see *why* a guest stopped.
    #[cfg(feature = "kvm")]
    pub fn last_run_error(&self, id: VmId) -> VmResult<Option<String>> {
        let inner = self.lock_inner()?;
        let vm = inner.vms.get(&id).ok_or(VmError::UnknownVm(id))?;
        Ok(vm.last_run_error.clone())
    }

    /// Non-KVM build: returns [`VmError::Unsupported`].
    #[cfg(not(feature = "kvm"))]
    pub fn last_run_error(&self, _id: VmId) -> VmResult<Option<String>> {
        Err(VmError::Unsupported(
            "vm-kvm: last_run_error requires the `kvm` feature",
        ))
    }

    /// The vsock device's virtio status register, if this VM has a
    /// vsock device (`VmConfig.vsock_cid` was set). `None` when there
    /// is no device. The guest's virtio core sets `ACKNOWLEDGE` |
    /// `DRIVER` once it recognizes the device during probe, so a
    /// non-zero status is a host-observable signal that the guest
    /// discovered our virtio-vsock device.
    #[cfg(feature = "kvm")]
    pub fn vsock_status(&self, id: VmId) -> VmResult<Option<u32>> {
        let inner = self.lock_inner()?;
        let vm = inner.vms.get(&id).ok_or(VmError::UnknownVm(id))?;
        Ok(vm
            .runtime
            .vsock
            .as_ref()
            .map(|b| b.device.lock().map(|d| d.transport().status()).unwrap_or(0)))
    }

    /// Non-KVM build: returns [`VmError::Unsupported`].
    #[cfg(not(feature = "kvm"))]
    pub fn vsock_status(&self, _id: VmId) -> VmResult<Option<u32>> {
        Err(VmError::Unsupported(
            "vm-kvm: vsock_status requires the `kvm` feature",
        ))
    }

    /// `true` once the guest's vsock driver has finished setup and set
    /// `DRIVER_OK` (it negotiated features and programmed the
    /// virtqueues). `None` when this VM has no vsock device. Unlike
    /// [`vsock_status`](Self::vsock_status) — which only needs the
    /// generic virtio-MMIO core to probe the device — `DRIVER_OK`
    /// requires a real in-guest virtio-vsock driver
    /// (`CONFIG_VIRTIO_VSOCKETS`), so it's the signal that the data
    /// path is live.
    #[cfg(feature = "kvm")]
    pub fn vsock_driver_ok(&self, id: VmId) -> VmResult<Option<bool>> {
        let inner = self.lock_inner()?;
        let vm = inner.vms.get(&id).ok_or(VmError::UnknownVm(id))?;
        Ok(vm.runtime.vsock.as_ref().map(|b| {
            b.device
                .lock()
                .map(|d| d.transport().driver_ok())
                .unwrap_or(false)
        }))
    }

    /// Non-KVM build: returns [`VmError::Unsupported`].
    #[cfg(not(feature = "kvm"))]
    pub fn vsock_driver_ok(&self, _id: VmId) -> VmResult<Option<bool>> {
        Err(VmError::Unsupported(
            "vm-kvm: vsock_driver_ok requires the `kvm` feature",
        ))
    }

    /// The virtio-net device's status register, if this VM has one.
    /// `None` when no net device is attached (real-mode / snapshot-
    /// restore paths today).
    ///
    /// The guest's virtio core sets `ACKNOWLEDGE | DRIVER` once it
    /// recognises the device during the virtio_mmio probe, so a
    /// non-zero status with `ACKNOWLEDGE` set is a host-observable
    /// signal that the guest found our virtio-net device. Used by
    /// the `virtio_net_boot.rs` integration test to poll for guest
    /// readiness without touching the data path.
    #[cfg(feature = "kvm")]
    pub fn net_status(&self, id: VmId) -> VmResult<Option<u32>> {
        let inner = self.lock_inner()?;
        let vm = inner.vms.get(&id).ok_or(VmError::UnknownVm(id))?;
        Ok(vm.runtime.net.as_ref().map(|b| b.status()))
    }

    /// Non-KVM build: returns [`VmError::Unsupported`].
    #[cfg(not(feature = "kvm"))]
    pub fn net_status(&self, _id: VmId) -> VmResult<Option<u32>> {
        Err(VmError::Unsupported(
            "vm-kvm: net_status requires the `kvm` feature",
        ))
    }

    /// `true` once the guest's `virtio_net` driver has finished
    /// bringing up the device (set `DRIVER_OK` after feature
    /// negotiation + queue setup). `None` when no net device is
    /// attached. Unlike [`net_status`](Self::net_status) — which
    /// only needs the generic virtio-MMIO core to probe the device
    /// — `DRIVER_OK` requires the kernel's `virtio_net` driver,
    /// so it's the signal that the data path is live.
    #[cfg(feature = "kvm")]
    pub fn net_driver_ok(&self, id: VmId) -> VmResult<Option<bool>> {
        let inner = self.lock_inner()?;
        let vm = inner.vms.get(&id).ok_or(VmError::UnknownVm(id))?;
        Ok(vm.runtime.net.as_ref().map(|b| b.driver_ok()))
    }

    /// Non-KVM build: returns [`VmError::Unsupported`].
    #[cfg(not(feature = "kvm"))]
    pub fn net_driver_ok(&self, _id: VmId) -> VmResult<Option<bool>> {
        Err(VmError::Unsupported(
            "vm-kvm: net_driver_ok requires the `kvm` feature",
        ))
    }

    /// Shared handle to the smoltcp userspace TCP/IP stack attached
    /// to the VM's virtio-net device, when the VM was created with
    /// [`vm_core::NetBackendChoice::Smoltcp`] *and* the crate was
    /// built with the `virtio-net-smoltcp` feature. Any other
    /// configuration returns `None`.
    ///
    /// A caller that wants to bridge external TCP connections into
    /// the guest wraps this handle in a
    /// [`virtio_net::TcpProxy`](virtio_net::TcpProxy) — the
    /// `Arc<SmoltcpBackend>` can be cloned across accept-and-bridge
    /// threads without any further plumbing.
    #[cfg(feature = "virtio-net-smoltcp")]
    pub fn net_smoltcp_backend(
        &self,
        id: VmId,
    ) -> VmResult<Option<std::sync::Arc<virtio_net::SmoltcpBackend>>> {
        let inner = self.lock_inner()?;
        let vm = inner.vms.get(&id).ok_or(VmError::UnknownVm(id))?;
        Ok(vm.runtime.net_smoltcp.as_ref().map(Arc::clone))
    }

    /// Build a minimal, compile-time-validated boot plan without touching
    /// `/dev/kvm`.
    ///
    /// This is the first M1 slice we can land in a non-KVM sandbox: it proves
    /// the feature-gated dependencies compile together and that we can derive
    /// guest memory / command-line structures from [`VmConfig`].
    #[cfg(feature = "kvm")]
    #[allow(dead_code)]
    pub(crate) fn boot_plan(cfg: &VmConfig) -> VmResult<KvmBootPlan> {
        KvmBootPlan::from_config(cfg)
    }
}

#[cfg(feature = "kvm")]
impl KvmHypervisor {
    fn lock_inner(&self) -> VmResult<std::sync::MutexGuard<'_, Inner>> {
        self.inner
            .lock()
            .map_err(|_| VmError::Backend("vm-kvm: hypervisor state mutex poisoned".into()))
    }

    #[cfg(feature = "virtio-net-smoltcp")]
    fn runtime_endpoints(runtime: &KvmVmRuntime) -> Vec<VmEndpoint> {
        runtime
            .port_proxies
            .iter()
            .map(|proxy| proxy.endpoint.clone())
            .collect()
    }

    #[cfg(not(feature = "virtio-net-smoltcp"))]
    fn runtime_endpoints(_runtime: &KvmVmRuntime) -> Vec<VmEndpoint> {
        Vec::new()
    }

    #[cfg(feature = "virtio-net-smoltcp")]
    fn build_port_proxies(
        cfg: &VmConfig,
        backend: &Option<Arc<virtio_net::SmoltcpBackend>>,
    ) -> VmResult<Vec<PortProxy>> {
        if cfg.port_forwards.is_empty() {
            return Ok(Vec::new());
        }
        let backend = backend.as_ref().ok_or_else(|| {
            VmError::Backend(
                "vm-kvm: port forwarding requires NetBackendChoice::Smoltcp".to_owned(),
            )
        })?;
        let mut proxies = Vec::with_capacity(cfg.port_forwards.len());
        for forward in &cfg.port_forwards {
            if forward.guest_port == 0 {
                return Err(VmError::Backend(
                    "vm-kvm: guest_port must be non-zero".to_owned(),
                ));
            }
            let host_address: std::net::IpAddr = forward.host_address.parse().map_err(|e| {
                VmError::Backend(format!(
                    "vm-kvm: invalid host address {:?}: {e}",
                    forward.host_address
                ))
            })?;
            if !host_address.is_loopback() {
                return Err(VmError::Backend(format!(
                    "vm-kvm: refusing non-loopback port-forward address {host_address}"
                )));
            }
            let listener = std::net::TcpListener::bind(std::net::SocketAddr::new(
                host_address,
                forward.host_port,
            ))
            .map_err(|e| {
                VmError::Backend(format!(
                    "vm-kvm: bind port proxy {}:{}: {e}",
                    forward.host_address, forward.host_port
                ))
            })?;
            let local = listener
                .local_addr()
                .map_err(|e| VmError::Backend(format!("vm-kvm: read bound proxy address: {e}")))?;
            let endpoint = VmEndpoint {
                guest_port: forward.guest_port,
                host_address: local.ip().to_string(),
                host_port: local.port(),
            };
            let guest_endpoint = virtio_net::IpEndpoint::new(
                virtio_net::IpAddress::Ipv4(virtio_net::DEFAULT_GUEST_IPV4.into()),
                forward.guest_port,
            );
            let stop = Arc::new(AtomicBool::new(false));
            let thread_stop = Arc::clone(&stop);
            let proxy = Arc::new(virtio_net::TcpProxy::new(
                Arc::clone(backend),
                guest_endpoint,
            ));
            let thread = thread::Builder::new()
                .name(format!("nanovm-proxy-{}", endpoint.host_port))
                .spawn(move || {
                    if let Err(error) = proxy.serve(listener, thread_stop) {
                        eprintln!("vm-kvm: virtio-net TCP proxy exited: {error}");
                    }
                })
                .map_err(|e| {
                    VmError::Backend(format!(
                        "vm-kvm: spawn proxy thread for host port {}: {e}",
                        endpoint.host_port
                    ))
                })?;
            proxies.push(PortProxy {
                endpoint,
                stop,
                thread: Some(thread),
            });
        }
        Ok(proxies)
    }

    fn build_runtime(&self, cfg: &VmConfig) -> VmResult<KvmVmRuntime> {
        if cfg.snapshot_dir.is_some() {
            return Err(VmError::Unsupported(
                "vm-kvm: snapshot restore is not implemented in M1",
            ));
        }
        if cfg.vcpus != 1 {
            return Err(VmError::Unsupported(
                "vm-kvm: M1 currently supports exactly one vCPU",
            ));
        }
        if cfg.flat_binary.is_some() && cfg.kernel.is_some() {
            return Err(VmError::Backend(
                "vm-kvm: VmConfig.kernel and VmConfig.flat_binary are mutually exclusive".into(),
            ));
        }
        if let Some(bytes) = cfg.flat_binary.as_ref() {
            return self.build_flat_runtime(cfg, bytes);
        }
        let kernel = cfg
            .kernel
            .as_ref()
            .ok_or_else(|| VmError::Backend("vm-kvm: kernel path is required".into()))?;
        let mut boot_plan = KvmBootPlan::from_config(cfg)?;
        if let Some(khz) = vcpu_tsc_khz(&self.kvm) {
            boot_plan.set_tsc_khz(khz)?;
        }
        let vm_fd = Arc::new(
            self.kvm
                .create_vm()
                .map_err(|e| VmError::Backend(format!("create VM: {e}")))?,
        );
        vm_fd
            .set_tss_address(
                usize::try_from(KVM_TSS_ADDRESS)
                    .map_err(|_| VmError::Backend("vm-kvm: TSS address overflow".into()))?,
            )
            .map_err(|e| VmError::Backend(format!("set TSS address: {e}")))?;
        let pit_config = kvm_pit_config {
            flags: KVM_PIT_SPEAKER_DUMMY,
            ..Default::default()
        };
        vm_fd
            .create_irq_chip()
            .map_err(|e| VmError::Backend(format!("create irqchip: {e}")))?;
        vm_fd
            .create_pit2(pit_config)
            .map_err(|e| VmError::Backend(format!("create PIT: {e}")))?;
        register_guest_memory(&vm_fd, &boot_plan.guest_mem)?;

        let mut kernel_file = File::open(kernel)
            .map_err(|e| VmError::Backend(format!("open kernel {}: {e}", kernel.display())))?;
        let kernel_load = BzImage::load(
            &boot_plan.guest_mem,
            Some(boot_plan.kernel_load_addr),
            &mut kernel_file,
            Some(GuestAddress(HIMEM_START)),
        )
        .map_err(|e| VmError::Backend(format!("load bzImage {}: {e}", kernel.display())))?;
        // linux-loader returns the load base in `kernel_load`; the
        // 64-bit entry (`startup_64`) is BZIMAGE_64BIT_ENTRY_OFFSET
        // past it. We enter the vCPU already in long mode, so jumping
        // to the load base (offset 0 = the 32-bit `startup_32`) would
        // decode 32-bit boot code as 64-bit instructions and triple-
        // fault. Add the offset to land on `startup_64`.
        let entry_point = GuestAddress(
            kernel_load
                .kernel_load
                .raw_value()
                .checked_add(BZIMAGE_64BIT_ENTRY_OFFSET)
                .ok_or_else(|| VmError::Backend("vm-kvm: entry point overflow".into()))?,
        );
        // Diagnostic: surface where linux-loader placed the kernel and
        // the computed 64-bit entry. Shown under `cargo test
        // --nocapture`; cheap and only on the kernel-boot path.
        eprintln!(
            "vm-kvm: bzImage loaded — load_base={:#x} entry(startup_64)={:#x} himem={:#x}",
            kernel_load.kernel_load.raw_value(),
            entry_point.raw_value(),
            HIMEM_START,
        );
        let cmdline_size = boot_plan.cmdline_size()?;
        load_cmdline(
            &boot_plan.guest_mem,
            GuestAddress(CMDLINE_START),
            &boot_plan.cmdline,
        )
        .map_err(|e| VmError::Backend(format!("load kernel cmdline: {e}")))?;
        // Optional initramfs: load high in guest RAM and tell the
        // kernel about it via the boot params' ramdisk fields.
        let initrd = match cfg.initrd.as_ref() {
            Some(path) => Some(load_initrd(&boot_plan.guest_mem, path)?),
            None => None,
        };
        if let Some((addr, size)) = initrd {
            eprintln!(
                "vm-kvm: initramfs loaded — addr={:#x} size={size}",
                addr.raw_value(),
            );
        }
        configure_linux_boot(
            &boot_plan.guest_mem,
            kernel_load.setup_header,
            GuestAddress(CMDLINE_START),
            cmdline_size,
            initrd,
        )?;

        // virtio-MMIO vsock device. The guest discovers it via the
        // `virtio_mmio.device=` cmdline param that from_config appends
        // when vsock_cid is set (the kernel has no device-tree/ACPI in
        // this minimal boot). The device is shared with the vCPU
        // thread, which routes MMIO exits in VSOCK_MMIO_BASE..+SIZE
        // into it and injects VSOCK_MMIO_IRQ when virtqueue buffers
        // complete.
        let vsock = cfg.vsock_cid.map(|cid| {
            eprintln!("vm-kvm: virtio-vsock device at {VSOCK_MMIO_BASE:#x} (guest_cid={cid})",);
            let mut device = virtio_vsock::VsockDevice::new(
                u64::from(cid),
                virtio_vsock::TableConfig {
                    local_cid: virtio_vsock::HOST_CID,
                    default_buf_alloc: VSOCK_DEFAULT_BUF_ALLOC,
                    ..Default::default()
                },
            );
            // Accept guest-initiated connections to the agent port. The
            // guest agent connects out to (HOST_CID, VSOCK_HOST_PORT)
            // in a later slice; registering the listener now is
            // harmless and keeps the host ready.
            device.listen(VSOCK_HOST_PORT);
            VsockBackend {
                device: Arc::new(Mutex::new(device)),
                guest_mem: boot_plan.guest_mem.clone(),
                vm_fd: Arc::clone(&vm_fd),
                irq: VSOCK_MMIO_IRQ,
                rpc_in_flight: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                event: Arc::new((Mutex::new(0), Condvar::new())),
            }
        });

        // virtio-net device. Every KVM VM gets a NIC; which transport
        // sits behind it comes from `cfg.net_backend`. MAC is a fixed
        // locally-administered OUI/suffix — fine for the one-VM-at-a-
        // time demo path; multi-VM allocators come later.
        //
        // `NetBackendChoice::Mock` keeps every existing virtio bring-
        // up test working end-to-end without a host network stack.
        // `Smoltcp` plugs the userspace TCP/IP backend in; a caller
        // can then pull the backend handle via `net_smoltcp_backend`
        // and wrap it in a `TcpProxy` for host-side byte forwarding.
        const DEFAULT_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
        let net = match cfg.net_backend {
            vm_core::NetBackendChoice::Mock => Some(virtio_net_dev::NetBackend::with_mock_backend(
                DEFAULT_MAC,
                boot_plan.guest_mem.clone(),
                Arc::clone(&vm_fd),
            )),
            vm_core::NetBackendChoice::Smoltcp => {
                #[cfg(feature = "virtio-net-smoltcp")]
                {
                    // The smoltcp handle gets attached to the runtime
                    // below so callers can later wrap it in a proxy.
                    None // real path lives inside the cfg block below
                }
                #[cfg(not(feature = "virtio-net-smoltcp"))]
                {
                    eprintln!(
                        "vm-kvm: NetBackendChoice::Smoltcp requested but crate was built \
                         without the `virtio-net-smoltcp` feature; falling back to Mock. \
                         Rebuild with `--features virtio-net-smoltcp` to enable."
                    );
                    Some(virtio_net_dev::NetBackend::with_mock_backend(
                        DEFAULT_MAC,
                        boot_plan.guest_mem.clone(),
                        Arc::clone(&vm_fd),
                    ))
                }
            }
            vm_core::NetBackendChoice::Tap => {
                // The Tap datapath relies on
                // `vm_core::host_netsetup::NetworkSandbox` having
                // already created the persistent `nvt-<id>`
                // interface (with the nft ruleset loaded and, when
                // requested, the tc qdisc installed) BEFORE this
                // runtime is built. The control plane holds the
                // sandbox handle; here we only attach a fd to the
                // existing interface, by name.
                //
                // Guest networking stays OFF by default: if
                // `sandbox_id` is `None` (misconfigured caller) or
                // the TAP attach fails for any reason, we fall
                // back to `Mock` with a loud warning rather than
                // boot a guest with a routed path that has not
                // been validated. See
                // `docs/network-policy-kvm-validation.md`.
                let attached = cfg.sandbox_id.as_deref().and_then(|id| {
                    let iface = format!("nvt-{id}");
                    match virtio_net::TapDevice::attach(&iface) {
                        Ok(tap) => Some(tap),
                        Err(e) => {
                            eprintln!(
                                "vm-kvm: NetBackendChoice::Tap: TapDevice::attach(`{iface}`) \
                                 failed ({e}); falling back to Mock. The host-side \
                                 NetworkSandbox for this id must exist before the VM \
                                 runtime is built."
                            );
                            None
                        }
                    }
                });
                match attached {
                    Some(tap) => Some(virtio_net_dev::NetBackend::with_tap_backend(
                        DEFAULT_MAC,
                        tap,
                        boot_plan.guest_mem.clone(),
                        Arc::clone(&vm_fd),
                    )),
                    None => {
                        if cfg.sandbox_id.is_none() {
                            eprintln!(
                                "vm-kvm: NetBackendChoice::Tap selected but \
                                 VmConfig.sandbox_id is None; falling back to Mock. \
                                 The control plane must generate a sandbox_id for \
                                 every Tap VM — a customer-chosen id is never valid."
                            );
                        }
                        Some(virtio_net_dev::NetBackend::with_mock_backend(
                            DEFAULT_MAC,
                            boot_plan.guest_mem.clone(),
                            Arc::clone(&vm_fd),
                        ))
                    }
                }
            }
        };

        // Smoltcp fast-path: build the net backend here (not above)
        // so we can also hold onto the Arc<SmoltcpBackend> handle.
        // Rust won't let us put a `virtio_net::SmoltcpBackend`
        // reference in the earlier `let net = match …` branch
        // without widening its type to the feature-gated struct —
        // simpler to populate the two fields side-by-side.
        #[cfg(feature = "virtio-net-smoltcp")]
        let (net, net_smoltcp, net_wake_driver) = match (net, cfg.net_backend) {
            (None, vm_core::NetBackendChoice::Smoltcp) => {
                let (nb, smoltcp, wake_driver) = virtio_net_dev::NetBackend::with_smoltcp_backend(
                    DEFAULT_MAC,
                    boot_plan.guest_mem.clone(),
                    Arc::clone(&vm_fd),
                );
                (Some(nb), Some(smoltcp), Some(wake_driver))
            }
            (nb, _) => (nb, None, None),
        };
        #[cfg(feature = "virtio-net-smoltcp")]
        let port_proxies = Self::build_port_proxies(cfg, &net_smoltcp)?;

        Ok(KvmVmRuntime {
            vm_fd,
            boot_plan,
            entry_point,
            serial_output: Arc::new(Mutex::new(Vec::new())),
            real_mode: false,
            vsock,
            net,
            #[cfg(feature = "virtio-net-smoltcp")]
            net_smoltcp,
            #[cfg(feature = "virtio-net-smoltcp")]
            net_wake_driver,
            #[cfg(feature = "virtio-net-smoltcp")]
            port_proxies,
        })
    }

    /// Build a runtime that executes `bytes` directly in 16-bit real
    /// mode at GPA 0. Skips the Linux bzImage / cmdline / GDT setup
    /// entirely — purely for tests / examples that exercise the KVM
    /// bring-up surface without a real kernel.
    fn build_flat_runtime(&self, cfg: &VmConfig, bytes: &[u8]) -> VmResult<KvmVmRuntime> {
        // `from_config_flat` skips the 2 MiB kernel-load-address
        // floor that the bzImage path requires — for a hand-rolled
        // real-mode test program, even a 4 KiB guest is plenty.
        let boot_plan = KvmBootPlan::from_config_flat(cfg)?;
        if (bytes.len() as u64) > boot_plan.memory_size_bytes() {
            return Err(VmError::Backend(format!(
                "vm-kvm: flat_binary ({} bytes) exceeds guest memory ({} bytes)",
                bytes.len(),
                boot_plan.memory_size_bytes(),
            )));
        }
        let vm_fd = Arc::new(
            self.kvm
                .create_vm()
                .map_err(|e| VmError::Backend(format!("create VM: {e}")))?,
        );
        // Deliberately NOT calling create_irq_chip / create_pit2
        // here. With an in-kernel LAPIC active, `HLT` enters
        // halted-waiting-for-interrupt and KVM_RUN doesn't return
        // VcpuExit::Hlt to userspace — the vCPU thread would block
        // forever. Real-mode test code doesn't poke the PIC anyway,
        // so the minimal-bring-up that `hello_kvm` uses is correct
        // here too.
        register_guest_memory(&vm_fd, &boot_plan.guest_mem)?;
        // Write the program at GPA 0 via vm-memory's checked write —
        // no unsafe required at this layer.
        boot_plan
            .guest_mem
            .write_slice(bytes, GuestAddress(0))
            .map_err(|e| VmError::Backend(format!("write flat_binary at GPA 0: {e}")))?;
        Ok(KvmVmRuntime {
            vm_fd,
            boot_plan,
            entry_point: GuestAddress(0),
            serial_output: Arc::new(Mutex::new(Vec::new())),
            real_mode: true,
            // Real-mode flat binaries don't get virtio devices.
            vsock: None,
            net: None,
            #[cfg(feature = "virtio-net-smoltcp")]
            net_smoltcp: None,
            #[cfg(feature = "virtio-net-smoltcp")]
            net_wake_driver: None,
            #[cfg(feature = "virtio-net-smoltcp")]
            port_proxies: Vec::new(),
        })
    }

    fn spawn_vcpu(&self, id: VmId, runtime: &KvmVmRuntime) -> VmResult<KvmVcpuThread> {
        let mut vcpu = runtime
            .vm_fd
            .create_vcpu(0)
            .map_err(|e| VmError::Backend(format!("create vCPU for {id}: {e}")))?;
        if runtime.real_mode {
            configure_boot_vcpu_realmode(&self.kvm, &mut vcpu, runtime.entry_point)?;
        } else {
            configure_boot_vcpu(
                &self.kvm,
                &mut vcpu,
                &runtime.boot_plan.guest_mem,
                runtime.entry_point,
            )?;
        }
        Ok(self.spawn_vcpu_thread(id, vcpu, runtime))
    }

    /// Spawn the vCPU run loop for an already-created-and-configured `vcpu`
    /// (boot-configured or snapshot-restored). Wires up the stop/pause
    /// control channel, the serial sink, the vsock backend, and the MSR
    /// index list the pause path captures.
    fn spawn_vcpu_thread(&self, id: VmId, vcpu: VcpuFd, runtime: &KvmVmRuntime) -> KvmVcpuThread {
        let control = Arc::new(VcpuControl::default());
        let control_for_thread = Arc::clone(&control);
        let serial_output = Arc::clone(&runtime.serial_output);
        let vsock = runtime.vsock.clone();
        let net = runtime.net.clone();
        let msr_indices = Arc::clone(&self.msr_indices);
        let handle = thread::Builder::new()
            .name(format!("kvm-vcpu-{}", id.0))
            .spawn(move || {
                run_vcpu_loop(
                    vcpu,
                    serial_output,
                    control_for_thread,
                    vsock,
                    net,
                    msr_indices,
                )
            })
            .expect("spawn vCPU thread");
        KvmVcpuThread { control, handle }
    }

    fn reap_finished_vcpus(inner: &mut Inner) -> VmResult<()> {
        for vm in inner.vms.values_mut() {
            if vm
                .vcpu
                .as_ref()
                .is_some_and(|vcpu| vcpu.handle.is_finished())
            {
                let vcpu = vm.vcpu.take().expect("checked is_some above");
                vm.state = VmState::Stopped;
                let last_run_error = join_vcpu_thread(vcpu);
                Self::release_port_proxies(vm);
                vm.last_run_error = Some(last_run_error?);
            }
        }
        Ok(())
    }

    fn stop_vm(vm: &mut KvmVm, kick_signal: c_int) -> VmResult<()> {
        let Some(vcpu) = vm.vcpu.take() else {
            vm.state = VmState::Stopped;
            Self::release_port_proxies(vm);
            return Ok(());
        };
        vcpu.control.stop.store(true, Ordering::SeqCst);
        // Wake a paused thread too, so a stop during snapshot unblocks it.
        vcpu.control.cvar.notify_all();
        vcpu.handle
            .kill(kick_signal)
            .map_err(|e| VmError::Backend(format!("kick vCPU thread: {e}")))?;
        let last_run_error = join_vcpu_thread(vcpu);
        vm.state = VmState::Stopped;
        Self::release_port_proxies(vm);
        vm.last_run_error = Some(last_run_error?);
        Ok(())
    }

    #[cfg(feature = "virtio-net-smoltcp")]
    fn release_port_proxies(vm: &mut KvmVm) {
        for proxy in &vm.runtime.port_proxies {
            if let Some(forward) = vm
                .config
                .port_forwards
                .iter_mut()
                .find(|forward| forward.guest_port == proxy.endpoint.guest_port)
            {
                forward.host_port = proxy.endpoint.host_port;
            }
        }
        vm.runtime.port_proxies.clear();
    }

    #[cfg(not(feature = "virtio-net-smoltcp"))]
    fn release_port_proxies(_vm: &mut KvmVm) {}

    /// Stop a vCPU thread + drop the runtime for a VM that was never
    /// inserted into `inner.vms`. Used by the fail-closed branch of
    /// `restore()` to tear down a half-started restore when the G4
    /// post-fork entropy seal cannot be established. Any errors from
    /// the stop/join are logged but not surfaced: the caller is
    /// already returning the underlying seal failure as the primary
    /// error, and a secondary teardown error would obscure it.
    ///
    /// `runtime` is taken by value because its `Drop` is what
    /// releases the KVM fds, the vsock `Arc`, and any `PortProxy`
    /// listeners the restore registered — the parameter is
    /// load-bearing, not unused.
    /// Copy the tail of `runtime.serial_output` into a bounded buffer.
    /// Called before `shutdown_runtime` on fail-closed paths, so the
    /// error surface carries whatever the guest managed to print.
    fn drain_serial_tail(runtime: &KvmVmRuntime, max_bytes: usize) -> Vec<u8> {
        let Ok(buf) = runtime.serial_output.lock() else {
            return Vec::new();
        };
        if buf.len() <= max_bytes {
            buf.clone()
        } else {
            buf[buf.len() - max_bytes..].to_vec()
        }
    }

    fn shutdown_runtime(thread: KvmVcpuThread, runtime: KvmVmRuntime, kick_signal: c_int) {
        thread.control.stop.store(true, Ordering::SeqCst);
        thread.control.cvar.notify_all();
        if let Err(e) = thread.handle.kill(kick_signal) {
            eprintln!("vm-kvm: shutdown_runtime kick vCPU failed: {e}");
        }
        match join_vcpu_thread(thread) {
            Ok(_) => {}
            Err(e) => eprintln!("vm-kvm: shutdown_runtime vCPU join failed: {e}"),
        }
        drop(runtime);
    }

    /// On-disk directory for a snapshot id.
    ///
    /// `$NANOVM_SNAPSHOT_DIR` wins when set (the control plane sets it
    /// explicitly through `nanovm-fleet`). Otherwise the default is
    /// `$XDG_STATE_HOME/nanovm/snapshots` falling back to
    /// `$HOME/.local/state/nanovm/snapshots`. When neither `$XDG_STATE_HOME`
    /// nor `$HOME` is set, falls back to
    /// `std::env::temp_dir()/nanovm/snapshots` (usually
    /// `/tmp/nanovm/snapshots`). The old `/tmp/nanovm-snapshots` single
    /// shared directory was dropped: on modern Linux `/tmp` is usually
    /// tmpfs and blows its RAM-backed quota writing a multi-GiB VM memory
    /// snapshot (see the 2026-12-26 laptop run of
    /// `nanovm-jvm-bench --memory-mib 2048`).
    fn snapshot_dir(&self, id: SnapshotId) -> PathBuf {
        if let Some(dir) = std::env::var_os("NANOVM_SNAPSHOT_DIR") {
            return PathBuf::from(dir).join(id.0.to_string());
        }
        let base = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
            .unwrap_or_else(std::env::temp_dir);
        base.join("nanovm/snapshots").join(id.0.to_string())
    }

    fn read_network_snapshot(dir: &Path) -> VmResult<Option<NetworkSnapshot>> {
        let path = dir.join(NETWORK_SNAPSHOT_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|e| {
                VmError::Backend(format!(
                    "vm-kvm: parse network snapshot {}: {e}",
                    path.display()
                ))
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(VmError::Backend(format!(
                "vm-kvm: read network snapshot {}: {error}",
                path.display()
            ))),
        }
    }

    fn read_vsock_snapshot(dir: &Path) -> VmResult<Option<virtio_vsock::VsockDeviceSnapshot>> {
        let path = dir.join(VSOCK_SNAPSHOT_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|e| {
                VmError::Backend(format!(
                    "vm-kvm: parse vsock snapshot {}: {e}",
                    path.display()
                ))
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(VmError::Backend(format!(
                "vm-kvm: read vsock snapshot {}: {error}",
                path.display()
            ))),
        }
    }

    /// Request a pause, kick the vCPU out of `KVM_RUN`, and wait for the
    /// thread to park with its captured state. Returns that state; the
    /// caller must call [`resume_vcpu`](Self::resume_vcpu) afterwards.
    fn pause_and_take_state(&self, thread: &KvmVcpuThread) -> VmResult<vmstate::VcpuState> {
        use std::time::{Duration, Instant};
        thread.control.pause.store(true, Ordering::SeqCst);
        thread
            .handle
            .kill(self.kick_signal)
            .map_err(|e| VmError::Backend(format!("vm-kvm: kick vCPU for snapshot: {e}")))?;

        let mut slot = thread
            .control
            .slot
            .lock()
            .map_err(|_| VmError::Backend("vm-kvm: vcpu pause slot poisoned".into()))?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while slot.captured.is_none() {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or_else(|| VmError::Backend("vm-kvm: timed out pausing vCPU".into()))?;
            let (next, timeout) = thread
                .control
                .cvar
                .wait_timeout(slot, remaining)
                .map_err(|_| VmError::Backend("vm-kvm: vcpu pause slot poisoned".into()))?;
            slot = next;
            if timeout.timed_out() && slot.captured.is_none() {
                return Err(VmError::Backend("vm-kvm: timed out pausing vCPU".into()));
            }
        }
        let captured = slot.captured.take().expect("captured is Some");
        drop(slot);
        captured.map_err(VmError::Backend)
    }

    /// Release a vCPU thread parked by [`pause_and_take_state`].
    fn resume_vcpu(&self, thread: &KvmVcpuThread) {
        if let Ok(mut slot) = thread.control.slot.lock() {
            slot.resume = true;
            thread.control.cvar.notify_all();
        }
    }

    /// Rebuild a VM from a snapshot directory: fresh `VmFd` + irqchip/PIT,
    /// guest RAM loaded from the memory image, machine + vCPU state restored.
    /// Returns the runtime and the configured `VcpuFd` ready to run.
    fn restore_runtime(
        &self,
        manifest: &Manifest,
        dir: &Path,
        cfg: &VmConfig,
        network_state: Option<virtio_net_dev::NetDeviceSnapshot>,
        vsock_state: Option<virtio_vsock::VsockDeviceSnapshot>,
    ) -> VmResult<(KvmVmRuntime, VcpuFd)> {
        // Lazy CoW mapping: pages fault in from the snapshot file as the
        // guest touches them, and writes go to private anonymous copies.
        // N restores of the same snapshot share the read pages via the
        // page cache — "snapshot once, fork many".
        let guest_mem = cow_guest_memory(dir, manifest)?;
        let vm_fd = Arc::new(
            self.kvm
                .create_vm()
                .map_err(|e| VmError::Backend(format!("create VM: {e}")))?,
        );
        vm_fd
            .set_tss_address(
                usize::try_from(KVM_TSS_ADDRESS)
                    .map_err(|_| VmError::Backend("vm-kvm: TSS address overflow".into()))?,
            )
            .map_err(|e| VmError::Backend(format!("set TSS address: {e}")))?;
        let pit_config = kvm_pit_config {
            flags: KVM_PIT_SPEAKER_DUMMY,
            ..Default::default()
        };
        vm_fd
            .create_irq_chip()
            .map_err(|e| VmError::Backend(format!("create irqchip: {e}")))?;
        vm_fd
            .create_pit2(pit_config)
            .map_err(|e| VmError::Backend(format!("create PIT: {e}")))?;
        // Guest memory is already populated via the file-backed CoW mmap
        // built above — no eager load step.
        register_guest_memory(&vm_fd, &guest_mem)?;

        // Machine devices first (irqchip/PIT/clock), then the vCPU.
        vmstate::MachineState::read_from_dir(dir)?.restore(&vm_fd)?;
        let vcpu = vm_fd
            .create_vcpu(0)
            .map_err(|e| VmError::Backend(format!("create vCPU: {e}")))?;
        let cpuid = self
            .kvm
            .get_supported_cpuid(KVM_MAX_CPUID_ENTRIES)
            .map_err(|e| VmError::Backend(format!("get supported CPUID: {e}")))?;
        vcpu.set_cpuid2(&cpuid)
            .map_err(|e| VmError::Backend(format!("set CPUID: {e}")))?;
        vmstate::VcpuState::read_from_dir(dir)?.restore(&vcpu)?;

        let mut cmdline = Cmdline::new(KvmBootPlan::CMDLINE_CAPACITY)
            .map_err(|e| VmError::Backend(format!("kernel cmdline capacity: {e}")))?;
        if !manifest.kernel_cmdline.is_empty() {
            cmdline
                .insert_str(&manifest.kernel_cmdline)
                .map_err(|e| VmError::Backend(format!("restore kernel cmdline: {e}")))?;
        }
        let boot_plan = KvmBootPlan {
            guest_mem,
            kernel_load_addr: GuestAddress(0),
            initrd_load_addr: None,
            cmdline,
        };
        const DEFAULT_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
        #[cfg(not(feature = "virtio-net-smoltcp"))]
        let net = match (cfg.net_backend, network_state) {
            (vm_core::NetBackendChoice::Mock, Some(state)) => {
                let backend = virtio_net_dev::NetBackend::with_mock_backend(
                    DEFAULT_MAC,
                    boot_plan.guest_mem.clone(),
                    Arc::clone(&vm_fd),
                );
                backend.restore_state(state)?;
                Some(backend)
            }
            (vm_core::NetBackendChoice::Smoltcp, _) => {
                return Err(VmError::Unsupported(
                    "vm-kvm: restoring a smoltcp network snapshot requires \
                     the `virtio-net-smoltcp` feature",
                ));
            }
            _ => None,
        };
        #[cfg(feature = "virtio-net-smoltcp")]
        let (net, net_smoltcp, net_wake_driver) = match (cfg.net_backend, network_state) {
            (vm_core::NetBackendChoice::Mock, Some(state)) => {
                let backend = virtio_net_dev::NetBackend::with_mock_backend(
                    DEFAULT_MAC,
                    boot_plan.guest_mem.clone(),
                    Arc::clone(&vm_fd),
                );
                backend.restore_state(state)?;
                (Some(backend), None, None)
            }
            (vm_core::NetBackendChoice::Smoltcp, Some(state)) => {
                let (backend, smoltcp, wake) = virtio_net_dev::NetBackend::with_smoltcp_backend(
                    DEFAULT_MAC,
                    boot_plan.guest_mem.clone(),
                    Arc::clone(&vm_fd),
                );
                backend.restore_state(state)?;
                (Some(backend), Some(smoltcp), Some(wake))
            }
            _ => (None, None, None),
        };
        // Port forwards on the restore path are deferred: we bind
        // and spawn proxy threads only AFTER `post_fork_reseed`
        // succeeds, so no outside TCP can reach a tenant service
        // (TLS terminator, auth sidecar, HTTP app) in the fork
        // before its `/dev/urandom` has been re-seeded. The caller
        // (`restore`) installs the real proxies after the seal
        // succeeds; on refusal the runtime is torn down with its
        // empty proxy list. (Reapply of PR #392 follow-up that
        // was dropped by the squash.)
        #[cfg(feature = "virtio-net-smoltcp")]
        let port_proxies: Vec<PortProxy> = Vec::new();
        let vsock = vsock_state
            .map(|snap| {
                let device = virtio_vsock::VsockDevice::from_snapshot(snap)
                    .map_err(|e| VmError::Backend(format!("vm-kvm: restore vsock state: {e}")))?;
                Ok::<_, VmError>(VsockBackend {
                    device: Arc::new(Mutex::new(device)),
                    guest_mem: boot_plan.guest_mem.clone(),
                    vm_fd: Arc::clone(&vm_fd),
                    irq: VSOCK_MMIO_IRQ,
                    rpc_in_flight: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    event: Arc::new((Mutex::new(0), Condvar::new())),
                })
            })
            .transpose()?;
        let runtime = KvmVmRuntime {
            vm_fd,
            boot_plan,
            entry_point: GuestAddress(0),
            serial_output: Arc::new(Mutex::new(Vec::new())),
            real_mode: false,
            vsock,
            net,
            #[cfg(feature = "virtio-net-smoltcp")]
            net_smoltcp,
            #[cfg(feature = "virtio-net-smoltcp")]
            net_wake_driver,
            #[cfg(feature = "virtio-net-smoltcp")]
            port_proxies,
        };
        Ok((runtime, vcpu))
    }
}

/// Minimal KVM boot resources that can be prepared without creating a VM.
#[cfg(feature = "kvm")]
#[derive(Debug)]
#[allow(dead_code)]
pub(crate) struct KvmBootPlan {
    guest_mem: GuestMemoryMmap,
    kernel_load_addr: GuestAddress,
    initrd_load_addr: Option<GuestAddress>,
    cmdline: Cmdline,
}

#[cfg(feature = "kvm")]
#[allow(dead_code)]
impl KvmBootPlan {
    const CMDLINE_CAPACITY: usize = 4096;
    const KERNEL_LOAD_ADDR: u64 = 0x20_0000;
    const DEFAULT_CMDLINE: &str = "console=ttyS0 reboot=k panic=1 pci=off";

    fn from_config(cfg: &VmConfig) -> VmResult<Self> {
        let mem_size = cfg
            .memory_mib
            .checked_mul(1024 * 1024)
            .ok_or_else(|| VmError::Backend("memory size overflow".into()))?;
        let mem_len = usize::try_from(mem_size)
            .map_err(|_| VmError::Backend(format!("memory size {mem_size} does not fit usize")))?;
        let guest_mem = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), mem_len)])
            .map_err(|e| VmError::Backend(format!("guest memory layout: {e}")))?;
        if guest_mem.last_addr().raw_value() < Self::KERNEL_LOAD_ADDR {
            return Err(VmError::Backend(format!(
                "vm-kvm: guest memory must extend past kernel load address {:#x}",
                Self::KERNEL_LOAD_ADDR,
            )));
        }
        let mut cmdline = Cmdline::new(Self::CMDLINE_CAPACITY)
            .map_err(|e| VmError::Backend(format!("kernel cmdline capacity: {e}")))?;
        cmdline
            .insert_str(Self::DEFAULT_CMDLINE)
            .map_err(|e| VmError::Backend(format!("default kernel cmdline: {e}")))?;
        if !cfg.cmdline.is_empty() {
            cmdline
                .insert_str(&cfg.cmdline)
                .map_err(|e| VmError::Backend(format!("kernel cmdline: {e}")))?;
        }
        // Tell the guest's virtio_mmio driver where to find our vsock
        // device. Format: <size>@<base>:<irq>. No device-tree/ACPI in
        // this minimal boot, so this cmdline param is how the guest
        // discovers an MMIO virtio device.
        if cfg.vsock_cid.is_some() {
            cmdline
                .insert_str(format!(
                    "virtio_mmio.device={VSOCK_MMIO_SIZE:#x}@{VSOCK_MMIO_BASE:#x}:{VSOCK_MMIO_IRQ}"
                ))
                .map_err(|e| VmError::Backend(format!("vsock cmdline: {e}")))?;
        }

        // virtio-net device advertisement. Unconditional for now —
        // every KVM VM gets a NIC (see KvmVmRuntime::net construction).
        // Guest's virtio_mmio driver scans cmdline tokens with this
        // prefix and registers each as a separate device; the one
        // whose DeviceID reads back as 1 (VIRTIO_ID_NET) binds to the
        // in-tree `virtio_net` driver, exposing an `eth0` interface
        // in guest userspace. The driver reads DRIVER_OK status after
        // feature negotiation; sub-PR #C commit 5 adds the queue-drain
        // + IRQ-raise paths that actually move Ethernet frames.
        {
            use virtio_net_dev::{NET_MMIO_BASE, NET_MMIO_IRQ, NET_MMIO_SIZE};
            cmdline
                .insert_str(format!(
                    "virtio_mmio.device={NET_MMIO_SIZE:#x}@{NET_MMIO_BASE:#x}:{NET_MMIO_IRQ}"
                ))
                .map_err(|e| VmError::Backend(format!("virtio-net cmdline: {e}")))?;
        }

        // ------- vsock sidecar vars continue below -------
        if cfg.vsock_cid.is_some() {
            // The Linux init path hands unknown `key=value` cmdline
            // tokens to PID 1 as environment variables. The guest agent
            // reads NANOVM_AGENT_VSOCK to switch its transport from
            // stdio to AF_VSOCK and connect to (HOST_CID, this port).
            cmdline
                .insert_str(format!("NANOVM_AGENT_VSOCK={VSOCK_HOST_PORT}"))
                .map_err(|e| VmError::Backend(format!("vsock agent cmdline: {e}")))?;
        }
        Ok(Self {
            guest_mem,
            kernel_load_addr: GuestAddress(Self::KERNEL_LOAD_ADDR),
            initrd_load_addr: None,
            cmdline,
        })
    }

    /// Like [`Self::from_config`] but skips the kernel-load-address
    /// floor and the kernel cmdline plumbing. Intended for the
    /// `flat_binary` boot mode — a hand-rolled real-mode program at
    /// GPA 0 doesn't need either, and the floor would reject the
    /// tiny guest sizes flat-binary tests use.
    fn from_config_flat(cfg: &VmConfig) -> VmResult<Self> {
        let mem_size = cfg
            .memory_mib
            .checked_mul(1024 * 1024)
            .ok_or_else(|| VmError::Backend("memory size overflow".into()))?;
        let mem_len = usize::try_from(mem_size)
            .map_err(|_| VmError::Backend(format!("memory size {mem_size} does not fit usize")))?;
        if mem_len == 0 {
            return Err(VmError::Backend(
                "vm-kvm: flat_binary mode requires memory_mib >= 1".into(),
            ));
        }
        let guest_mem = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), mem_len)])
            .map_err(|e| VmError::Backend(format!("guest memory layout: {e}")))?;
        let cmdline = Cmdline::new(Self::CMDLINE_CAPACITY)
            .map_err(|e| VmError::Backend(format!("kernel cmdline capacity: {e}")))?;
        Ok(Self {
            guest_mem,
            kernel_load_addr: GuestAddress(0),
            initrd_load_addr: None,
            cmdline,
        })
    }

    /// Tell the guest its TSC frequency.
    ///
    /// Otherwise the guest measures it against the emulated PIT, which fails
    /// when the host is busy. The guest then drops the TSC and falls back to
    /// 10 ms `jiffies` timekeeping for the rest of its life, forks included.
    /// A value the caller put on the command line wins.
    fn set_tsc_khz(&mut self, khz: u32) -> VmResult<()> {
        if self.cmdline_string()?.contains("tsc_early_khz=") {
            return Ok(());
        }
        self.cmdline
            .insert_str(format!("tsc_early_khz={khz}"))
            .map_err(|e| VmError::Backend(format!("tsc cmdline: {e}")))
    }

    fn cmdline_size(&self) -> VmResult<usize> {
        self.cmdline
            .as_cstring()
            .map(|cmdline| cmdline.as_bytes_with_nul().len())
            .map_err(|e| VmError::Backend(format!("kernel cmdline CString: {e}")))
    }

    fn cmdline_string(&self) -> VmResult<String> {
        self.cmdline
            .as_cstring()
            .map_err(|e| VmError::Backend(format!("kernel cmdline CString: {e}")))
            .and_then(|cmdline| {
                cmdline
                    .into_string()
                    .map_err(|e| VmError::Backend(format!("kernel cmdline UTF-8: {e}")))
            })
    }

    fn memory_size_bytes(&self) -> u64 {
        self.guest_mem.last_addr().raw_value() + 1
    }

    fn open_kvm() -> VmResult<Kvm> {
        Kvm::new().map_err(|e| VmError::Backend(format!("open /dev/kvm: {e}")))
    }
}

#[cfg(feature = "kvm")]
impl Hypervisor for KvmHypervisor {
    fn create_vm(&self, cfg: &VmConfig) -> VmResult<VmHandle> {
        let runtime = self.build_runtime(cfg)?;
        let id = VmId::next();
        let vm = KvmVm {
            config: cfg.clone(),
            state: VmState::Created,
            runtime,
            vcpu: None,
            last_run_error: None,
        };
        let endpoints = Self::runtime_endpoints(&vm.runtime);
        let mut inner = self.lock_inner()?;
        inner.vms.insert(id, vm);
        Ok(VmHandle {
            id,
            state: VmState::Created,
            endpoints,
        })
    }

    fn start(&self, id: VmId) -> VmResult<()> {
        let mut inner = self.lock_inner()?;
        Self::reap_finished_vcpus(&mut inner)?;
        let vm = inner.vms.get_mut(&id).ok_or(VmError::UnknownVm(id))?;
        match vm.state {
            VmState::Created => {}
            VmState::Stopped => {
                vm.runtime = self.build_runtime(&vm.config)?;
                vm.last_run_error = None;
            }
            VmState::Running => {
                return Err(VmError::InvalidTransition {
                    id,
                    from: VmState::Running,
                    to: VmState::Running,
                })
            }
        }
        vm.vcpu = Some(self.spawn_vcpu(id, &vm.runtime)?);
        vm.state = VmState::Running;
        Ok(())
    }

    fn stop(&self, id: VmId) -> VmResult<()> {
        let mut inner = self.lock_inner()?;
        Self::reap_finished_vcpus(&mut inner)?;
        let vm = inner.vms.get_mut(&id).ok_or(VmError::UnknownVm(id))?;
        match vm.state {
            VmState::Running => Self::stop_vm(vm, self.kick_signal),
            other => Err(VmError::InvalidTransition {
                id,
                from: other,
                to: VmState::Stopped,
            }),
        }
    }

    fn state(&self, id: VmId) -> VmResult<VmState> {
        let mut inner = self.lock_inner()?;
        Self::reap_finished_vcpus(&mut inner)?;
        inner
            .vms
            .get(&id)
            .map(|vm| vm.state)
            .ok_or(VmError::UnknownVm(id))
    }

    fn snapshot(&self, id: VmId) -> VmResult<SnapshotId> {
        let mut inner = self.lock_inner()?;
        Self::reap_finished_vcpus(&mut inner)?;
        let snap_id = SnapshotId::next();
        let dir = self.snapshot_dir(snap_id);

        let (meta, network, config) = {
            let vm = inner.vms.get(&id).ok_or(VmError::UnknownVm(id))?;
            if vm.runtime.real_mode {
                return Err(VmError::Unsupported(
                    "vm-kvm: snapshot of a flat-binary VM is not supported",
                ));
            }
            if vm.state != VmState::Running {
                return Err(VmError::Backend(
                    "vm-kvm: snapshot requires a Running VM".into(),
                ));
            }
            let thread = vm
                .vcpu
                .as_ref()
                .ok_or_else(|| VmError::Backend("vm-kvm: Running VM has no vCPU thread".into()))?;

            // Pause the vCPU and take its self-captured architectural state.
            let vcpu_state = self.pause_and_take_state(thread)?;
            // The vCPU is parked. Quiesce virtio-net queue processing too:
            // the RX wake thread can otherwise modify guest rings/RAM while
            // the memory image is dumped.
            let net_quiesced = vm
                .runtime
                .net
                .as_ref()
                .map(|net| net.quiesce_for_snapshot());
            let network = net_quiesced.as_ref().map(|(_, state)| state.clone());
            // Capture vsock state while the vCPU is parked, so the
            // device's queue cursors and transport registers don't
            // move under us. The quiescence check runs here, under
            // the device mutex and after vCPU pause, so a guest
            // MMIO write can't land between check and capture. We
            // also refuse to snapshot if a host-side RPC is
            // in-flight — rpc_in_flight is set across the whole
            // request/response window.
            let vsock_snapshot = if let Some(backend) = vm.runtime.vsock.as_ref() {
                if backend
                    .rpc_in_flight
                    .load(std::sync::atomic::Ordering::SeqCst)
                {
                    self.resume_vcpu(thread);
                    return Err(VmError::Unsupported(
                        "vm-kvm: snapshot while a host→guest vsock RPC is in flight \
                         is not supported; wait for the RPC to complete",
                    ));
                }
                let mut device = backend.lock_device();
                // Firecracker-style snapshot: drop every live vsock
                // connection and queue a VIRTIO_VSOCK_EVENT_TRANSPORT_RESET
                // for the restored guest. Listeners stay. See
                // docs/vsock-snapshot-design.md.
                //
                // Check quiescence BEFORE mutating the live device so a
                // refused snapshot leaves the source VM untouched: if
                // the transport has a pending host→guest notify/interrupt
                // or the in-flight packet deques are non-empty, we return
                // Err without evicting any connection. (Reapply of
                // PR #392 follow-up that was dropped by the squash.)
                if !device.is_quiescent() {
                    drop(device);
                    self.resume_vcpu(thread);
                    return Err(VmError::Unsupported(
                        "vm-kvm: snapshot of a vsock device with pending host→guest \
                         notification or interrupt is not supported; wait for the \
                         device to settle first",
                    ));
                }
                device.drop_live_connections();
                Some(device.snapshot())
            } else {
                None
            };
            // The vCPU is parked: capture machine + memory consistently.
            let machine = vmstate::MachineState::capture(&vm.runtime.vm_fd);
            let mem_bytes = vm.runtime.boot_plan.memory_size_bytes();
            let cmdline = vm.runtime.boot_plan.cmdline_string().unwrap_or_default();

            // Write the snapshot dir; resume the vCPU regardless of the result.
            let write_result = (|| -> VmResult<()> {
                std::fs::create_dir_all(&dir)
                    .map_err(|e| VmError::Backend(format!("vm-kvm: create snapshot dir: {e}")))?;
                let mut manifest =
                    Manifest::new(snap_id.0, mem_bytes, PAGE_SIZE as u32, vm.config.vcpus)
                        .with_architecture(Architecture::X86_64);
                manifest.created_at_unix_ms = now_unix_ms();
                manifest.kernel_cmdline = cmdline.clone();
                manifest
                    .write_to_dir(&dir)
                    .map_err(|e| VmError::Backend(format!("vm-kvm: write manifest: {e}")))?;
                let config_bytes = serde_json::to_vec_pretty(&vm.config)
                    .map_err(|e| VmError::Backend(format!("vm-kvm: serialize config: {e}")))?;
                std::fs::write(dir.join(VM_CONFIG_FILE), config_bytes)
                    .map_err(|e| VmError::Backend(format!("vm-kvm: write config: {e}")))?;
                dump_memory(
                    &vm.runtime.boot_plan.guest_mem,
                    mem_bytes,
                    &manifest.backing_file_path(&dir),
                )?;
                vcpu_state.write_to_dir(&dir)?;
                machine?.write_to_dir(&dir)?;
                if let Some(device) = network.as_ref() {
                    let network_snapshot = NetworkSnapshot {
                        net_backend: vm.config.net_backend,
                        port_forwards: vm
                            .config
                            .port_forwards
                            .iter()
                            .cloned()
                            .map(|mut forward| {
                                // Restored forks must not collide with the
                                // source VM's fixed host listener. The fork
                                // response returns its newly allocated port.
                                forward.host_port = 0;
                                forward
                            })
                            .collect(),
                        device: device.clone(),
                    };
                    let bytes = serde_json::to_vec_pretty(&network_snapshot).map_err(|e| {
                        VmError::Backend(format!("vm-kvm: serialize network state: {e}"))
                    })?;
                    std::fs::write(dir.join(NETWORK_SNAPSHOT_FILE), bytes).map_err(|e| {
                        VmError::Backend(format!("vm-kvm: write network state: {e}"))
                    })?;
                }
                if let Some(vsock) = vsock_snapshot.as_ref() {
                    let bytes = serde_json::to_vec_pretty(vsock).map_err(|e| {
                        VmError::Backend(format!("vm-kvm: serialize vsock state: {e}"))
                    })?;
                    std::fs::write(dir.join(VSOCK_SNAPSHOT_FILE), bytes)
                        .map_err(|e| VmError::Backend(format!("vm-kvm: write vsock state: {e}")))?;
                }
                Ok(())
            })();

            // Source-side TRANSPORT_RESET delivery. `drop_live_connections`
            // set `pending_transport_reset=true` on the live device and
            // the capture a few lines up serialized that state so each
            // restored fork can replay it under `restore()`. The source
            // VM itself still needs the same slice to run against its
            // own guest — otherwise the source agent stays blocked in
            // `read()` on its now-dead vsock socket, the kernel sees no
            // interrupt, the reconnect loop never fires, and the source
            // appears silent on serial. Same primitive as the restore
            // path uses for the fork.
            if let Some(backend) = vm.runtime.vsock.as_ref() {
                let mem = GuestRamMem(&vm.runtime.boot_plan.guest_mem);
                let mut device = backend.lock_device();
                if device.transport_reset_pending() {
                    match device.process(&mem) {
                        Ok(raised) => {
                            drop(device);
                            if raised {
                                if let Err(e) = backend.pulse_irq() {
                                    eprintln!(
                                        "vm-kvm: WARNING pulse IRQ for source \
                                         TRANSPORT_RESET on snapshot failed: {e}"
                                    );
                                }
                            }
                        }
                        Err(e) => eprintln!(
                            "vm-kvm: WARNING vsock process to deliver source \
                             TRANSPORT_RESET on snapshot failed: {e}"
                        ),
                    }
                }
            }

            self.resume_vcpu(thread);
            write_result?;

            (
                SnapshotMeta {
                    id: snap_id,
                    vcpu_count: vm.config.vcpus,
                    memory_bytes: mem_bytes,
                    page_size: PAGE_SIZE as u32,
                    kernel_cmdline: cmdline,
                },
                network,
                vm.config.clone(),
            )
        };

        inner.snapshots.insert(
            snap_id,
            SnapshotEntry {
                dir,
                meta,
                network,
                config,
            },
        );
        Ok(snap_id)
    }

    fn restore(&self, snap: SnapshotId) -> VmResult<VmHandle> {
        // Opt-in phase timing (`NANOVM_TIMING=1`). Emits timestamps
        // and a MajFlt delta to stderr so the laptop-side benches
        // can grep them without a tracing subscriber. No behaviour
        // change when the env var is unset.
        let mut timing = timing::Timing::start("restore");
        let (dir, meta, network, source_config) = {
            let inner = self.lock_inner()?;
            let entry = inner
                .snapshots
                .get(&snap)
                .ok_or(VmError::UnknownSnapshot(snap))?;
            (
                entry.dir.clone(),
                entry.meta.clone(),
                entry.network.clone(),
                entry.config.clone(),
            )
        };
        let manifest = Manifest::read_from_dir(&dir)
            .map_err(|e| VmError::Backend(format!("vm-kvm: read snapshot manifest: {e}")))?;
        validate_platform(&manifest)?;
        if manifest.snapshot_id != snap.0
            || manifest.memory_bytes != meta.memory_bytes
            || manifest.page_size != meta.page_size
            || manifest.vcpu_count != meta.vcpu_count
        {
            return Err(VmError::Backend(
                "snapshot identity or geometry changed after registration".into(),
            ));
        }
        // Reconstruct the VM and resume it from the captured rip.
        let mut config = source_config;
        config.vcpus = meta.vcpu_count;
        config.memory_mib = meta.memory_bytes / (1024 * 1024);
        config.cmdline = meta.kernel_cmdline.clone();
        rewrite_config_for_fork_restore(&mut config);
        let vsock_state = Self::read_vsock_snapshot(&dir)?;
        // `runtime` is mutated below only under `virtio-net-smoltcp`
        // (post-reseed `runtime.port_proxies = …`); without the feature
        // the `mut` would read as unused, which CI's `-D warnings`
        // treats as a hard error.
        #[allow(unused_mut)]
        let (mut runtime, vcpu) =
            self.restore_runtime(&manifest, &dir, &config, network, vsock_state)?;
        timing.mark("runtime_restored");
        // If the snapshot carried a pending vsock transport-reset
        // event, deliver it into the guest's event queue NOW — before
        // the vCPU runs any guest code — so the virtio_transport
        // driver sees it the first time the guest polls. See
        // docs/vsock-snapshot-design.md.
        // Diagnostics collected across the restore wait for the
        // fail-closed error below. The booleans reflect the branch
        // actually taken; `vsock_reset_irq_raised` only carries real
        // signal when `vsock_reset_was_pending` is true.
        let mut vsock_reset_was_pending = false;
        let mut vsock_reset_process_ok = false;
        let mut vsock_reset_irq_raised = false;
        // Starts false; only set true on the branch that actually
        // pulsed the IRQ successfully. Reading this back for diag
        // only makes sense when `vsock_reset_irq_raised` is also
        // true — otherwise no pulse was attempted.
        let mut vsock_reset_irq_ok = false;
        if let Some(backend) = runtime.vsock.as_ref() {
            let mem = GuestRamMem(&runtime.boot_plan.guest_mem);
            let mut device = backend.lock_device();
            if device.transport_reset_pending() {
                vsock_reset_was_pending = true;
                match device.process(&mem) {
                    Ok(raised) => {
                        vsock_reset_process_ok = true;
                        vsock_reset_irq_raised = raised;
                        drop(device);
                        if raised {
                            // The event-queue completion is only
                            // visible to the guest driver once the
                            // KVM IRQ line pulses; without this the
                            // restored agent would not see the end
                            // of its session until some later kick.
                            // (Reapply of PR #392 follow-up that was
                            // dropped by the squash.)
                            match backend.pulse_irq() {
                                Ok(()) => vsock_reset_irq_ok = true,
                                Err(e) => eprintln!(
                                    "vm-kvm: WARNING pulse IRQ for TRANSPORT_RESET on restore failed: {e}"
                                ),
                            }
                        }
                    }
                    Err(e) => eprintln!(
                        "vm-kvm: WARNING vsock process to deliver TRANSPORT_RESET on restore failed: {e}"
                    ),
                }
            }
        }
        // Fail-closed preflight (PR 429): if the G4 seal is required
        // but the VM has no vsock channel to the guest-agent, refuse
        // the restore before the vCPU is spawned. Before PR 429 the
        // reseed was silently skipped in this configuration, even
        // though `require_fork_entropy_seal` defaulted to `true`, so
        // a fork briefly ran tenant code with the snapshot's stale
        // `/dev/urandom` bytes and stale `fork_id`. Doing this check
        // before `spawn_vcpu_thread` (rather than after it alongside
        // the reseed-RPC failure path) means no guest code runs at
        // all when the config is incoherent with the seal. The
        // `require_fork_entropy_seal = false` opt-out exists for lab
        // harnesses (unit tests, benches) that explicitly accept
        // running tenant code without a fresh CRNG.
        require_fork_entropy_seal_preflight(
            config.require_fork_entropy_seal,
            config.expect_fork_hook,
            runtime.vsock.is_some(),
        )?;
        // Allocate before launching the vCPU so a host entropy error leaves
        // no running guest. NotifyFork and WaitForForkHookDone share this id.
        let fork_id = runtime.vsock.as_ref().map(|_| new_fork_id()).transpose()?;
        let id = VmId::next();
        let thread = self.spawn_vcpu_thread(id, vcpu, &runtime);
        timing.mark("vcpu_spawned");
        // G4 post-fork entropy and fork-id announcement, after the
        // vCPU thread is spawned so the guest-agent has a chance to
        // boot and connect out over vsock.
        //
        // When `require_fork_entropy_seal` is set (the default for
        // every tenant VM), a reseed failure is fatal: we tear down
        // the half-started VM and surface the error, so no fork can
        // run tenant code with stale `/dev/urandom` bytes or a stale
        // `fork_id`. The opt-out path exists only for lab harnesses
        // (unit tests, benchmarks) that explicitly accept that
        // trade-off.
        if let (Some(backend), Some(fork_id)) = (&runtime.vsock, &fork_id) {
            if let Err(e) = post_fork_reseed(backend, fork_id) {
                if config.require_fork_entropy_seal {
                    // Snapshot whatever the forked guest printed to
                    // serial before we tear it down, so the laptop
                    // thread (and any post-mortem) has something to
                    // look at: the VM is never inserted into
                    // `inner.vms`, so `serial_output(id)` cannot read
                    // it out after the fact. Also include a bare-bones
                    // vCPU-progress report (entries, last exit kind)
                    // and the TRANSPORT_RESET delivery trail so we can
                    // tell apart "vCPU never ran" from "vCPU ran but
                    // the reset event / its IRQ did not land".
                    let serial_tail = Self::drain_serial_tail(&runtime, 16 * 1024);
                    let vm_entries = thread.control.vm_entries.load(Ordering::Relaxed);
                    let last_exit_kind = thread.control.last_exit_kind.load(Ordering::Relaxed);
                    let established = runtime
                        .vsock
                        .as_ref()
                        .map(|b| b.established_connection().is_some())
                        .unwrap_or(false);
                    Self::shutdown_runtime(thread, runtime, self.kick_signal);
                    return Err(VmError::Backend(format!(
                        "vm-kvm: post-fork entropy seal failed, restore aborted: {e}\n\
                         --- diag ---\n\
                         vcpu_entries={vm_entries} last_exit_kind={last_exit_kind} \
                         (1=IoOut 2=IoIn 3=MmioRd 4=MmioWr 5=Hlt 6=Shutdown 7=Intr \
                         8=FailEntry 9=InternalErr 10=OtherOk 11=EINTR 12=OtherErr)\n\
                         vsock_reset_was_pending={vsock_reset_was_pending} \
                         vsock_reset_process_ok={vsock_reset_process_ok} \
                         vsock_reset_irq_raised={vsock_reset_irq_raised} \
                         vsock_reset_irq_ok={vsock_reset_irq_ok} \
                         established_connection_at_fail={established}\n\
                         --- guest serial (last {serial_len} bytes) ---\n{serial}--- end guest serial ---",
                        serial_len = serial_tail.len(),
                        serial = String::from_utf8_lossy(&serial_tail),
                    )));
                }
                eprintln!("vm-kvm: WARNING post-fork reseed failed (opted out of seal): {e}");
            }
            timing.mark("reseed_done");
        } else {
            timing.mark("reseed_skipped");
        }
        // After the kernel-side reseed (above), optionally wait for
        // the guest's userspace fork hook to confirm it has
        // refreshed any in-process entropy pools (e.g. the JVM's
        // `SecureRandom`). The kernel reseed closes the CRNG
        // window; the userspace reseed closes the window where a
        // language-level PRNG can serve pre-snapshot bytes.
        //
        // Gated on `cfg.expect_fork_hook`: a guest that carries
        // no fork hook would time out on every fork. Templates
        // and bench binaries that ship a hook flip this on at the
        // entry point. See `docs/fork-entropy-design.md` §7.
        if config.expect_fork_hook {
            if let (Some(backend), Some(fork_id)) = (&runtime.vsock, &fork_id) {
                if let Err(e) = wait_for_fork_hook(backend, fork_id, config.fork_hook_timeout) {
                    let serial_tail = Self::drain_serial_tail(&runtime, 16 * 1024);
                    Self::shutdown_runtime(thread, runtime, self.kick_signal);
                    return Err(VmError::Backend(format!(
                        "vm-kvm: fork-hook gate failed, restore aborted: {e}\n\
                         expect_fork_hook=true fork_hook_timeout={:?} fork_id={fork_id}\n\
                         --- guest serial (last {serial_len} bytes) ---\n{serial}--- end guest serial ---",
                        config.fork_hook_timeout,
                        serial_len = serial_tail.len(),
                        serial = String::from_utf8_lossy(&serial_tail),
                    )));
                }
                timing.mark("fork_hook_done");
            } else {
                // expect_fork_hook=true with no vsock is a
                // producer-side bug: the guest cannot possibly
                // ack. Fail closed rather than silently opening
                // port-forward on stale userspace entropy.
                Self::shutdown_runtime(thread, runtime, self.kick_signal);
                return Err(VmError::Backend(
                    "vm-kvm: expect_fork_hook=true but runtime.vsock is None; \
                     a userspace fork hook cannot ack without a vsock backend"
                        .into(),
                ));
            }
        }
        // Reseed (and, where requested, the userspace hook) has
        // succeeded, or has been explicitly opted out of. Only
        // now do we bind the port-forward listeners: a tenant
        // service in the fork becomes externally reachable
        // strictly after its `/dev/urandom` has been re-seeded
        // and any in-process PRNG hook has refreshed, closing
        // the window where a TLS or token service could answer
        // with keys derived from a stale CRNG or stale
        // `SecureRandom`. (Reapply of PR #392 follow-up that
        // was dropped by the squash.)
        #[cfg(feature = "virtio-net-smoltcp")]
        {
            match Self::build_port_proxies(&config, &runtime.net_smoltcp) {
                Ok(proxies) => runtime.port_proxies = proxies,
                Err(e) => {
                    Self::shutdown_runtime(thread, runtime, self.kick_signal);
                    return Err(e);
                }
            }
        }
        let endpoints = Self::runtime_endpoints(&runtime);
        let mut inner = self.lock_inner()?;
        inner.vms.insert(
            id,
            KvmVm {
                config,
                state: VmState::Running,
                runtime,
                vcpu: Some(thread),
                last_run_error: None,
            },
        );
        timing.finish();
        Ok(VmHandle {
            id,
            state: VmState::Running,
            endpoints,
        })
    }

    fn destroy(&self, id: VmId) -> VmResult<()> {
        let mut inner = self.lock_inner()?;
        Self::reap_finished_vcpus(&mut inner)?;
        let mut vm = inner.vms.remove(&id).ok_or(VmError::UnknownVm(id))?;
        if vm.state == VmState::Running {
            Self::stop_vm(&mut vm, self.kick_signal)?;
        }
        Ok(())
    }

    fn list_vms(&self) -> VmResult<Vec<VmHandle>> {
        let mut inner = self.lock_inner()?;
        Self::reap_finished_vcpus(&mut inner)?;
        Ok(inner
            .vms
            .iter()
            .map(|(id, vm)| VmHandle {
                id: *id,
                state: vm.state,
                endpoints: Self::runtime_endpoints(&vm.runtime),
            })
            .collect())
    }

    fn list_snapshots(&self) -> VmResult<Vec<SnapshotId>> {
        Ok(self.lock_inner()?.snapshots.keys().copied().collect())
    }

    fn delete_snapshot(&self, snap: SnapshotId) -> VmResult<()> {
        let mut inner = self.lock_inner()?;
        let entry = inner
            .snapshots
            .remove(&snap)
            .ok_or(VmError::UnknownSnapshot(snap))?;
        // Best-effort directory removal: the id is already gone from the map,
        // so a leftover directory is a disk-space concern, not a correctness one.
        let _ = std::fs::remove_dir_all(&entry.dir);
        Ok(())
    }

    fn snapshot_meta(&self, snap: SnapshotId) -> VmResult<SnapshotMeta> {
        self.lock_inner()?
            .snapshots
            .get(&snap)
            .map(|e| e.meta.clone())
            .ok_or(VmError::UnknownSnapshot(snap))
    }

    fn snapshot_export_dir(&self, snap: SnapshotId) -> VmResult<Option<std::path::PathBuf>> {
        let inner = self.lock_inner()?;
        let entry = inner
            .snapshots
            .get(&snap)
            .ok_or(VmError::UnknownSnapshot(snap))?;
        Ok(Some(entry.dir.clone()))
    }

    fn snapshot_adopt(&self, dir: &std::path::Path) -> VmResult<SnapshotId> {
        // Validate the source dir parses as a real snapshot before
        // taking any locks or copying files. A malformed import
        // should fail loud at the API boundary.
        let manifest = Manifest::read_from_dir(dir).map_err(|e| {
            VmError::Backend(format!(
                "vm-kvm: adopt: read manifest from {}: {e}",
                dir.display()
            ))
        })?;
        validate_adoptable_snapshot(dir, &manifest)?;
        let new_id = SnapshotId::next();
        let target = self.snapshot_dir(new_id);

        // Copy the whole directory tree into our managed snapshot
        // location. We don't symlink because the caller's temp dir
        // is expected to be deleted right after this returns.
        std::fs::create_dir_all(&target).map_err(|e| {
            VmError::Backend(format!("vm-kvm: adopt: mkdir {}: {e}", target.display()))
        })?;
        for entry in std::fs::read_dir(dir).map_err(|e| {
            VmError::Backend(format!("vm-kvm: adopt: read_dir {}: {e}", dir.display()))
        })? {
            let entry =
                entry.map_err(|e| VmError::Backend(format!("vm-kvm: adopt: entry: {e}")))?;
            let src = entry.path();
            let dst = target.join(entry.file_name());
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                // Snapshot dirs are flat today (manifest +
                // memory.cow + vcpu state + machine state). If a
                // nested dir appears, refuse rather than implement
                // recursive copy for something we don't expect.
                return Err(VmError::Backend(format!(
                    "vm-kvm: adopt: unexpected nested directory {}",
                    src.display()
                )));
            }
            if src.file_name() == Some(std::ffi::OsStr::new(Manifest::FILE_NAME)) {
                std::fs::copy(&src, &dst).map_err(|e| {
                    VmError::Backend(format!(
                        "vm-kvm: adopt: copy {} -> {}: {e}",
                        src.display(),
                        dst.display()
                    ))
                })?;
            } else {
                // Snapshot state is immutable after capture. Linking it
                // keeps a fleet restore at metadata-copy cost while the
                // restored VM maps the backing file MAP_PRIVATE. Fall
                // back to a real copy for filesystems without hardlinks.
                hard_link_or_copy(&src, &dst).map_err(|e| {
                    VmError::Backend(format!(
                        "vm-kvm: adopt: link-or-copy {} -> {}: {e}",
                        src.display(),
                        dst.display()
                    ))
                })?;
            }
        }

        // The on-disk manifest was written by whatever produced the
        // export, so we trust its geometry rather than re-deriving
        // it. Rewrite the snapshot_id field to the freshly-assigned
        // value (otherwise the manifest's id stays the producer's
        // value, which is confusing).
        let mut adopted_manifest = manifest.clone();
        adopted_manifest.snapshot_id = new_id.0;
        adopted_manifest.write_to_dir(&target).map_err(|e| {
            VmError::Backend(format!(
                "vm-kvm: adopt: rewrite manifest at {}: {e}",
                target.display()
            ))
        })?;

        let meta = SnapshotMeta {
            id: new_id,
            vcpu_count: manifest.vcpu_count,
            memory_bytes: manifest.memory_bytes,
            page_size: manifest.page_size,
            kernel_cmdline: manifest.kernel_cmdline.clone(),
        };
        let mut base_config = match std::fs::read(dir.join(VM_CONFIG_FILE)) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| VmError::Backend(format!("vm-kvm: adopt: parse vm config: {e}")))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => VmConfig::default(),
            Err(error) => {
                return Err(VmError::Backend(format!(
                    "vm-kvm: adopt: read vm config: {error}"
                )));
            }
        };
        base_config.vcpus = manifest.vcpu_count;
        base_config.memory_mib = manifest.memory_bytes / (1024 * 1024);
        base_config.cmdline.clone_from(&manifest.kernel_cmdline);
        base_config.snapshot_dir = None;
        for forward in &mut base_config.port_forwards {
            forward.host_port = 0;
        }
        let network_snapshot = Self::read_network_snapshot(&target)?;
        if base_config.kernel.is_some() && network_snapshot.is_none() {
            return Err(VmError::Backend(
                "vm-kvm: adopt: Linux snapshot is missing network.json".to_owned(),
            ));
        }
        // Align vsock_cid with on-disk vsock.json so the restored
        // runtime and the cmdline agree on whether the VM has a
        // vsock device, and on which cid. Without this, an
        // adopted snapshot whose VM_CONFIG_FILE was stripped of
        // its vsock_cid (or that was serialized before vsock was
        // enabled on the originating VM) would restore a
        // VsockBackend but boot without the matching
        // `virtio_mmio.device=` cmdline.
        let adopted_vsock = Self::read_vsock_snapshot(&target)?;
        match (&adopted_vsock, base_config.vsock_cid) {
            (Some(snap), None) => {
                let cid: u32 = snap.guest_cid().try_into().map_err(|_| {
                    VmError::Backend(format!(
                        "vm-kvm: adopt: vsock.json guest_cid {} does not fit in u32",
                        snap.guest_cid()
                    ))
                })?;
                base_config.vsock_cid = Some(cid);
            }
            (Some(snap), Some(cfg_cid)) if u64::from(cfg_cid) != snap.guest_cid() => {
                return Err(VmError::Backend(format!(
                    "vm-kvm: adopt: vm.config vsock_cid {cfg_cid} disagrees with \
                     vsock.json guest_cid {}",
                    snap.guest_cid()
                )));
            }
            _ => {}
        }
        let (network, config) = match network_snapshot {
            Some(snapshot) => {
                base_config.net_backend = snapshot.net_backend;
                base_config.port_forwards = snapshot
                    .port_forwards
                    .into_iter()
                    .map(|mut forward| {
                        forward.host_port = 0;
                        forward
                    })
                    .collect();
                (Some(snapshot.device), base_config)
            }
            None => (None, base_config),
        };
        let mut inner = self.lock_inner()?;
        inner.snapshots.insert(
            new_id,
            SnapshotEntry {
                dir: target,
                meta,
                network,
                config,
            },
        );
        Ok(new_id)
    }

    fn vm_meta(&self, id: VmId) -> VmResult<VmMeta> {
        let mut inner = self.lock_inner()?;
        Self::reap_finished_vcpus(&mut inner)?;
        let vm = inner.vms.get(&id).ok_or(VmError::UnknownVm(id))?;
        Ok(VmMeta {
            id,
            state: vm.state,
            vcpus: vm.config.vcpus,
            memory_mib: vm.config.memory_mib,
            kernel_cmdline: vm.runtime.boot_plan.cmdline_string()?,
            snapshot_dir: vm.config.snapshot_dir.clone(),
        })
    }

    fn exec_in_guest(&self, id: VmId, req: GuestExecRequest) -> VmResult<GuestExecResult> {
        // Clone the backend out so we don't hold the hypervisor-wide
        // lock while polling for the agent connection and its reply.
        let backend = {
            let inner = self.lock_inner()?;
            let vm = inner.vms.get(&id).ok_or(VmError::UnknownVm(id))?;
            vm.runtime.vsock.clone().ok_or(VmError::Unsupported(
                "vm-kvm: exec_in_guest requires a vsock device (set VmConfig.vsock_cid)",
            ))?
        };
        exec_over_vsock(&backend, req)
    }

    fn exec_in_guest_stream(
        &self,
        id: VmId,
        req: GuestExecRequest,
    ) -> VmResult<Box<dyn vm_core::ExecStream>> {
        let backend = {
            let inner = self.lock_inner()?;
            let vm = inner.vms.get(&id).ok_or(VmError::UnknownVm(id))?;
            vm.runtime.vsock.clone().ok_or(VmError::Unsupported(
                "vm-kvm: exec_in_guest_stream requires a vsock device (set VmConfig.vsock_cid)",
            ))?
        };
        exec_stream_over_vsock(&backend, req)
    }

    fn write_file(&self, id: VmId, path: String, content: Vec<u8>, mode: u32) -> VmResult<u64> {
        let backend = {
            let inner = self.lock_inner()?;
            let vm = inner.vms.get(&id).ok_or(VmError::UnknownVm(id))?;
            if vm.state != VmState::Running {
                // The trait documents that this RPC requires a
                // Running VM; without this preflight an idle vsock
                // would block for 15s and surface as a generic
                // backend timeout, hiding the real cause.
                return Err(VmError::InvalidTransition {
                    id,
                    from: vm.state,
                    to: VmState::Running,
                });
            }
            vm.runtime.vsock.clone().ok_or(VmError::Unsupported(
                "vm-kvm: write_file requires a vsock device (set VmConfig.vsock_cid)",
            ))?
        };
        // Body size is capped by the proto framing (MAX_FRAME_BYTES);
        // surface that to the caller as Backend rather than silently
        // truncating downstream.
        let path_for_msg = path.clone();
        let resp = rpc_oneshot(
            &backend,
            proto::RequestBody::WriteFile {
                path,
                content,
                mode,
            },
            std::time::Duration::from_secs(30),
        )?;
        match resp {
            proto::ResponseBody::Written { bytes } => Ok(bytes),
            other => Err(VmError::Backend(format!(
                "vm-kvm: unexpected write_file response for {path_for_msg:?}: {other:?}"
            ))),
        }
    }

    fn read_file(&self, id: VmId, path: String) -> VmResult<Vec<u8>> {
        let backend = {
            let inner = self.lock_inner()?;
            let vm = inner.vms.get(&id).ok_or(VmError::UnknownVm(id))?;
            if vm.state != VmState::Running {
                return Err(VmError::InvalidTransition {
                    id,
                    from: vm.state,
                    to: VmState::Running,
                });
            }
            vm.runtime.vsock.clone().ok_or(VmError::Unsupported(
                "vm-kvm: read_file requires a vsock device (set VmConfig.vsock_cid)",
            ))?
        };
        let path_for_msg = path.clone();
        let resp = rpc_oneshot(
            &backend,
            proto::RequestBody::ReadFile { path },
            std::time::Duration::from_secs(30),
        )?;
        match resp {
            proto::ResponseBody::FileContent { content } => Ok(content),
            other => Err(VmError::Backend(format!(
                "vm-kvm: unexpected read_file response for {path_for_msg:?}: {other:?}"
            ))),
        }
    }
}

#[cfg(not(feature = "kvm"))]
impl Hypervisor for KvmHypervisor {
    fn create_vm(&self, _cfg: &VmConfig) -> VmResult<VmHandle> {
        Err(unsupported())
    }

    fn start(&self, _id: VmId) -> VmResult<()> {
        Err(unsupported())
    }

    fn stop(&self, _id: VmId) -> VmResult<()> {
        Err(unsupported())
    }

    fn state(&self, _id: VmId) -> VmResult<VmState> {
        Err(unsupported())
    }

    fn snapshot(&self, _id: VmId) -> VmResult<SnapshotId> {
        Err(unsupported())
    }

    fn restore(&self, _snap: SnapshotId) -> VmResult<VmHandle> {
        Err(unsupported())
    }

    fn destroy(&self, _id: VmId) -> VmResult<()> {
        Err(unsupported())
    }

    fn list_vms(&self) -> VmResult<Vec<VmHandle>> {
        Err(unsupported())
    }

    fn list_snapshots(&self) -> VmResult<Vec<SnapshotId>> {
        Err(unsupported())
    }

    fn delete_snapshot(&self, _snap: SnapshotId) -> VmResult<()> {
        Err(unsupported())
    }

    fn snapshot_meta(&self, _snap: SnapshotId) -> VmResult<SnapshotMeta> {
        Err(unsupported())
    }

    fn vm_meta(&self, _id: VmId) -> VmResult<VmMeta> {
        Err(unsupported())
    }

    fn exec_in_guest(&self, _id: VmId, _req: GuestExecRequest) -> VmResult<GuestExecResult> {
        Err(unsupported())
    }

    fn write_file(&self, _id: VmId, _path: String, _content: Vec<u8>, _mode: u32) -> VmResult<u64> {
        Err(unsupported())
    }

    fn read_file(&self, _id: VmId, _path: String) -> VmResult<Vec<u8>> {
        Err(unsupported())
    }
}

#[cfg(feature = "kvm")]
fn register_guest_memory(vm_fd: &VmFd, guest_mem: &GuestMemoryMmap) -> VmResult<()> {
    for (slot, region) in guest_mem.iter().enumerate() {
        let userspace_addr = region
            .get_host_address(MemoryRegionAddress(0))
            .map_err(|e| {
                VmError::Backend(format!("resolve host address for memslot {slot}: {e}"))
            })? as u64;
        let mem_region = kvm_userspace_memory_region {
            slot: u32::try_from(slot)
                .map_err(|_| VmError::Backend(format!("too many guest memory regions: {slot}")))?,
            guest_phys_addr: region.start_addr().raw_value(),
            memory_size: region.len(),
            userspace_addr,
            flags: 0,
        };
        // SAFETY: `GuestMemoryMmap` owns the backing mapping for the lifetime of the VM runtime,
        // each memslot is registered once with a non-overlapping region, and the host address
        // returned by `vm-memory` points at the beginning of that live mapping.
        unsafe {
            vm_fd
                .set_user_memory_region(mem_region)
                .map_err(|e| VmError::Backend(format!("register memslot {slot}: {e}")))?;
        }
    }
    Ok(())
}

#[cfg(feature = "kvm")]
fn configure_linux_boot(
    guest_mem: &GuestMemoryMmap,
    setup_header: Option<setup_header>,
    cmdline_addr: GuestAddress,
    cmdline_size: usize,
    initrd: Option<(GuestAddress, usize)>,
) -> VmResult<()> {
    let mut params = boot_params::default();
    if let Some(header) = setup_header {
        params.hdr = header;
    }
    params.hdr.type_of_loader = KERNEL_LOADER_OTHER;
    params.hdr.boot_flag = KERNEL_BOOT_FLAG_MAGIC;
    params.hdr.header = KERNEL_HDR_MAGIC;
    params.hdr.kernel_alignment = KERNEL_MIN_ALIGNMENT_BYTES;
    params.hdr.cmd_line_ptr = u32::try_from(cmdline_addr.raw_value())
        .map_err(|_| VmError::Backend("vm-kvm: cmdline address does not fit boot params".into()))?;
    params.hdr.cmdline_size = u32::try_from(cmdline_size)
        .map_err(|_| VmError::Backend("vm-kvm: cmdline size does not fit boot params".into()))?;
    if let Some((addr, size)) = initrd {
        // The 32-bit ramdisk fields only reach 4 GiB; our guests are
        // far smaller, and load_initrd places the image well under
        // that, but check anyway so a future large-RAM guest fails
        // loudly instead of truncating the pointer.
        params.hdr.ramdisk_image = u32::try_from(addr.raw_value()).map_err(|_| {
            VmError::Backend("vm-kvm: initrd address does not fit boot params".into())
        })?;
        params.hdr.ramdisk_size = u32::try_from(size)
            .map_err(|_| VmError::Backend("vm-kvm: initrd size does not fit boot params".into()))?;
    }
    add_e820_entry(&mut params, 0, SYSTEM_MEM_START, E820_RAM)?;
    add_e820_entry(
        &mut params,
        SYSTEM_MEM_START,
        SYSTEM_MEM_SIZE,
        E820_RESERVED,
    )?;
    let mem_end = guest_mem.last_addr().raw_value() + 1;
    if mem_end > HIMEM_START {
        add_e820_entry(&mut params, HIMEM_START, mem_end - HIMEM_START, E820_RAM)?;
    }
    LinuxBootConfigurator::write_bootparams(
        &BootParams::new(&params, GuestAddress(ZERO_PAGE_START)),
        guest_mem,
    )
    .map_err(|e| VmError::Backend(format!("write Linux boot params: {e}")))
}

#[cfg(feature = "kvm")]
fn add_e820_entry(params: &mut boot_params, addr: u64, size: u64, mem_type: u32) -> VmResult<()> {
    if usize::from(params.e820_entries) >= params.e820_table.len() {
        return Err(VmError::Backend("vm-kvm: e820 table is full".into()));
    }
    let entry = &mut params.e820_table[usize::from(params.e820_entries)];
    entry.addr = addr;
    entry.size = size;
    entry.type_ = mem_type;
    params.e820_entries += 1;
    Ok(())
}

/// Read an initramfs from `path` and copy it into guest RAM as high
/// as it'll fit, page-aligned. Returns `(load_addr, size)` for the
/// caller to stuff into the boot params' ramdisk fields.
///
/// Placing it high keeps it clear of the kernel image (loaded at
/// `KERNEL_LOAD_ADDR`), the cmdline, and the zero page — all of
/// which live low. The kernel relocates/unpacks it during early
/// boot, so the exact address only needs to be valid RAM the kernel
/// won't clobber before it consumes the ramdisk.
#[cfg(feature = "kvm")]
fn load_initrd(
    guest_mem: &GuestMemoryMmap,
    path: &std::path::Path,
) -> VmResult<(GuestAddress, usize)> {
    let bytes = std::fs::read(path)
        .map_err(|e| VmError::Backend(format!("read initrd {}: {e}", path.display())))?;
    let size = bytes.len();
    if size == 0 {
        return Err(VmError::Backend("vm-kvm: initrd is empty".into()));
    }
    let mem_end = guest_mem.last_addr().raw_value() + 1;
    // Page-align the load address down from the top of RAM.
    let raw = mem_end
        .checked_sub(size as u64)
        .ok_or_else(|| VmError::Backend("vm-kvm: initrd larger than guest memory".into()))?;
    let load_addr = raw & !(PAGE_SIZE - 1);
    if load_addr < HIMEM_START {
        return Err(VmError::Backend(format!(
            "vm-kvm: initrd ({size} bytes) leaves no room above himem {HIMEM_START:#x} \
             in a {mem_end:#x}-byte guest",
        )));
    }
    guest_mem
        .write_slice(&bytes, GuestAddress(load_addr))
        .map_err(|e| VmError::Backend(format!("write initrd into guest memory: {e}")))?;
    Ok((GuestAddress(load_addr), size))
}

/// TSC frequency a new vCPU runs at, or `None` if KVM cannot report it.
///
/// Read from a throwaway vCPU, because the kernel command line is written
/// before the VM's own vCPU exists.
#[cfg(feature = "kvm")]
fn vcpu_tsc_khz(kvm: &Kvm) -> Option<u32> {
    let vm = kvm.create_vm().ok()?;
    let khz = vm.create_vcpu(0).ok()?.get_tsc_khz().ok()?;
    (khz > 0).then_some(khz)
}

#[cfg(feature = "kvm")]
fn configure_boot_vcpu(
    kvm: &Kvm,
    vcpu: &mut VcpuFd,
    guest_mem: &GuestMemoryMmap,
    entry_point: GuestAddress,
) -> VmResult<()> {
    let cpuid = kvm
        .get_supported_cpuid(KVM_MAX_CPUID_ENTRIES)
        .map_err(|e| VmError::Backend(format!("get supported CPUID: {e}")))?;
    vcpu.set_cpuid2(&cpuid)
        .map_err(|e| VmError::Backend(format!("set CPUID: {e}")))?;
    setup_fpu(vcpu)?;
    setup_regs(vcpu, entry_point)?;
    setup_sregs(guest_mem, vcpu)?;
    Ok(())
}

/// Bring up a vCPU in 16-bit real mode at `CS:base=0, selector=0,
/// rip=entry_point`. Mirrors what the `hello_kvm` example does for
/// the raw kvm-ioctls path, just shared through the Hypervisor
/// trait. Skips the protected-mode / long-mode / paging setup
/// `setup_sregs` does for kernel boots — propagating that to a
/// hand-rolled real-mode binary would leave the vCPU unable to
/// execute the program at GPA 0.
#[cfg(feature = "kvm")]
fn configure_boot_vcpu_realmode(
    kvm: &Kvm,
    vcpu: &mut VcpuFd,
    entry_point: GuestAddress,
) -> VmResult<()> {
    let cpuid = kvm
        .get_supported_cpuid(KVM_MAX_CPUID_ENTRIES)
        .map_err(|e| VmError::Backend(format!("get supported CPUID: {e}")))?;
    vcpu.set_cpuid2(&cpuid)
        .map_err(|e| VmError::Backend(format!("set CPUID: {e}")))?;
    setup_fpu(vcpu)?;
    let mut sregs = vcpu
        .get_sregs()
        .map_err(|e| VmError::Backend(format!("get sregs (realmode): {e}")))?;
    sregs.cs.base = 0;
    sregs.cs.selector = 0;
    vcpu.set_sregs(&sregs)
        .map_err(|e| VmError::Backend(format!("set sregs (realmode): {e}")))?;
    let regs = kvm_regs {
        rip: entry_point.raw_value(),
        rflags: 0x2,
        ..Default::default()
    };
    vcpu.set_regs(&regs)
        .map_err(|e| VmError::Backend(format!("set regs (realmode): {e}")))?;
    Ok(())
}

#[cfg(feature = "kvm")]
fn setup_fpu(vcpu: &VcpuFd) -> VmResult<()> {
    let fpu = kvm_fpu {
        fcw: 0x37f,
        mxcsr: 0x1f80,
        ..Default::default()
    };
    vcpu.set_fpu(&fpu)
        .map_err(|e| VmError::Backend(format!("set FPU registers: {e}")))
}

#[cfg(feature = "kvm")]
fn setup_regs(vcpu: &VcpuFd, entry_point: GuestAddress) -> VmResult<()> {
    let regs = kvm_regs {
        rflags: 0x2,
        rip: entry_point.raw_value(),
        rsp: BOOT_STACK_POINTER,
        rbp: BOOT_STACK_POINTER,
        rsi: ZERO_PAGE_START,
        ..Default::default()
    };
    vcpu.set_regs(&regs)
        .map_err(|e| VmError::Backend(format!("set base registers: {e}")))
}

#[cfg(feature = "kvm")]
fn setup_sregs(guest_mem: &GuestMemoryMmap, vcpu: &VcpuFd) -> VmResult<()> {
    let mut sregs = vcpu
        .get_sregs()
        .map_err(|e| VmError::Backend(format!("get special registers: {e}")))?;
    configure_segments_and_sregs(guest_mem, &mut sregs)?;
    setup_page_tables(guest_mem, &mut sregs)?;
    vcpu.set_sregs(&sregs)
        .map_err(|e| VmError::Backend(format!("set special registers: {e}")))
}

#[cfg(feature = "kvm")]
fn configure_segments_and_sregs(
    guest_mem: &GuestMemoryMmap,
    sregs: &mut kvm_sregs,
) -> VmResult<()> {
    let gdt_table = [
        gdt_entry(0, 0, 0),
        gdt_entry(0xa09b, 0, 0xfffff),
        gdt_entry(0xc093, 0, 0xfffff),
        gdt_entry(0x808b, 0, 0xfffff),
    ];
    let code_seg = kvm_segment_from_gdt(gdt_table[1], 1);
    let data_seg = kvm_segment_from_gdt(gdt_table[2], 2);
    let tss_seg = kvm_segment_from_gdt(gdt_table[3], 3);

    write_gdt_table(&gdt_table, guest_mem)?;
    sregs.gdt.base = BOOT_GDT_OFFSET;
    sregs.gdt.limit = u16::try_from(mem::size_of_val(&gdt_table) - 1)
        .map_err(|_| VmError::Backend("vm-kvm: GDT limit overflow".into()))?;

    write_idt_value(0, guest_mem)?;
    sregs.idt.base = BOOT_IDT_OFFSET;
    sregs.idt.limit = u16::try_from(mem::size_of::<u64>() - 1)
        .map_err(|_| VmError::Backend("vm-kvm: IDT limit overflow".into()))?;

    sregs.cs = code_seg;
    sregs.ds = data_seg;
    sregs.es = data_seg;
    sregs.fs = data_seg;
    sregs.gs = data_seg;
    sregs.ss = data_seg;
    sregs.tr = tss_seg;
    sregs.cr0 |= X86_CR0_PE;
    sregs.efer |= EFER_LME | EFER_LMA;
    Ok(())
}

#[cfg(feature = "kvm")]
fn write_gdt_table(table: &[u64], guest_mem: &GuestMemoryMmap) -> VmResult<()> {
    let boot_gdt_addr = GuestAddress(BOOT_GDT_OFFSET);
    for (index, entry) in table.iter().enumerate() {
        let addr = guest_mem
            .checked_offset(boot_gdt_addr, index * mem::size_of::<u64>())
            .ok_or_else(|| VmError::Backend("vm-kvm: GDT write overflow".into()))?;
        guest_mem
            .write_obj(*entry, addr)
            .map_err(|e| VmError::Backend(format!("write GDT entry {index}: {e}")))?;
    }
    Ok(())
}

#[cfg(feature = "kvm")]
fn write_idt_value(value: u64, guest_mem: &GuestMemoryMmap) -> VmResult<()> {
    guest_mem
        .write_obj(value, GuestAddress(BOOT_IDT_OFFSET))
        .map_err(|e| VmError::Backend(format!("write IDT: {e}")))
}

#[cfg(feature = "kvm")]
fn setup_page_tables(guest_mem: &GuestMemoryMmap, sregs: &mut kvm_sregs) -> VmResult<()> {
    let boot_pml4_addr = GuestAddress(PML4_START);
    let boot_pdpte_addr = GuestAddress(PDPTE_START);
    let boot_pde_addr = GuestAddress(PDE_START);

    guest_mem
        .write_obj(boot_pdpte_addr.raw_value() | 0x03, boot_pml4_addr)
        .map_err(|e| VmError::Backend(format!("write PML4 entry: {e}")))?;
    guest_mem
        .write_obj(boot_pde_addr.raw_value() | 0x03, boot_pdpte_addr)
        .map_err(|e| VmError::Backend(format!("write PDPTE entry: {e}")))?;
    for index in 0..512u64 {
        guest_mem
            .write_obj((index << 21) | 0x83, GuestAddress(PDE_START + (index * 8)))
            .map_err(|e| VmError::Backend(format!("write PDE entry {index}: {e}")))?;
    }

    sregs.cr3 = boot_pml4_addr.raw_value();
    sregs.cr4 |= X86_CR4_PAE;
    sregs.cr0 |= X86_CR0_PG | X86_CR0_ET;
    Ok(())
}

#[cfg(feature = "kvm")]
fn run_vcpu_loop(
    mut vcpu: VcpuFd,
    serial_output: Arc<Mutex<Vec<u8>>>,
    control: Arc<VcpuControl>,
    vsock: Option<VsockBackend>,
    net: Option<virtio_net_dev::NetBackend>,
    msr_indices: Arc<Vec<u32>>,
) -> VmResult<()> {
    loop {
        // Re-check stop before every KVM_RUN. The kick signal handler is a
        // no-op; if a kick lands between KVM_RUN calls it's consumed
        // silently, leaving only this check to surface a stop request.
        if control.stop.load(Ordering::SeqCst) {
            break;
        }
        // A snapshot request parks the thread here after capturing its own
        // state; this is the only place that owns the VcpuFd.
        if control.pause.load(Ordering::SeqCst) {
            pause_and_capture(&vcpu, &control, &msr_indices);
            if control.stop.load(Ordering::SeqCst) {
                break;
            }
            continue;
        }
        control.vm_entries.fetch_add(1, Ordering::Relaxed);
        let run_result = vcpu.run();
        let exit_kind: u32 = match &run_result {
            Ok(VcpuExit::IoOut(..)) => 1,
            Ok(VcpuExit::IoIn(..)) => 2,
            Ok(VcpuExit::MmioRead(..)) => 3,
            Ok(VcpuExit::MmioWrite(..)) => 4,
            Ok(VcpuExit::Hlt) => 5,
            Ok(VcpuExit::Shutdown) => 6,
            Ok(VcpuExit::Intr) => 7,
            Ok(VcpuExit::FailEntry(..)) => 8,
            Ok(VcpuExit::InternalError) => 9,
            Ok(_) => 10,
            Err(e) if e.errno() == EINTR => 11,
            Err(_) => 12,
        };
        control.last_exit_kind.store(exit_kind, Ordering::Relaxed);
        match run_result {
            Ok(VcpuExit::IoOut(port, data)) => handle_io_out(port, data, &serial_output)?,
            Ok(VcpuExit::IoIn(port, data)) => handle_io_in(port, data),
            Ok(VcpuExit::MmioRead(addr, data)) => {
                data.fill(0);
                if let Some(backend) = vsock.as_ref() {
                    if let Some(offset) = backend.window_offset(addr) {
                        backend.read(offset, data);
                    }
                }
                // virtio-net MMIO window dispatch. The free function
                // `virtio_net_dev::window_offset` means we check the
                // range even if `net` is None — a buggy guest that
                // probes the net address with no device installed just
                // sees zeros (the `data.fill(0)` above).
                if let Some(net) = net.as_ref() {
                    if let Some(offset) = virtio_net_dev::window_offset(addr) {
                        net.read(offset, data);
                    }
                }
            }
            Ok(VcpuExit::MmioWrite(addr, data)) => {
                if let Some(backend) = vsock.as_ref() {
                    if let Some(offset) = backend.window_offset(addr) {
                        backend.write(offset, data)?;
                    }
                }
                // virtio-net MMIO write dispatch. `NetBackend::write`
                // returns `Some(queue_idx)` when the write was a
                // `QueueNotify` kick — we then drain that queue:
                // process TX (guest→host frames) or fill RX
                // (host→guest frames) through the virtio-net consumer
                // from sub-PR #B.2, then raise the device's IRQ via
                // `KVM_IRQ_LINE` if any chain completed.
                if let Some(net) = net.as_ref() {
                    if let Some(offset) = virtio_net_dev::window_offset(addr) {
                        if let Some(queue_idx) = net.write(offset, data) {
                            net.drain_queue(queue_idx)?;
                        }
                    }
                }
            }
            Ok(VcpuExit::Hlt) => break,
            Ok(VcpuExit::Shutdown) => {
                // Shutdown == triple fault (or an explicit guest
                // shutdown). During kernel bring-up it almost always
                // means the guest faulted on or near entry. Capture
                // register state so the failure is diagnosable rather
                // than a silent "0 bytes, Stopped". A real-mode test
                // program that HLTs hits the Hlt arm above, so this
                // path is kernel-boot-specific.
                let regs_diag = match vcpu.get_regs() {
                    Ok(r) => format!(
                        "rip={:#x} rsp={:#x} rflags={:#x} rax={:#x} rbx={:#x} rsi={:#x} rdi={:#x}",
                        r.rip, r.rsp, r.rflags, r.rax, r.rbx, r.rsi, r.rdi,
                    ),
                    Err(e) => format!("get_regs failed: {e}"),
                };
                let sregs_diag = match vcpu.get_sregs() {
                    Ok(s) => format!(
                        "cr0={:#x} cr3={:#x} cr4={:#x} efer={:#x} \
                         cs.base={:#x} cs.sel={:#x} cs.l={} cs.db={} cs.present={}",
                        s.cr0,
                        s.cr3,
                        s.cr4,
                        s.efer,
                        s.cs.base,
                        s.cs.selector,
                        s.cs.l,
                        s.cs.db,
                        s.cs.present,
                    ),
                    Err(e) => format!("get_sregs failed: {e}"),
                };
                return Err(VmError::Backend(format!(
                    "vcpu SHUTDOWN (triple fault?): {regs_diag} | {sregs_diag}"
                )));
            }
            Ok(VcpuExit::Intr) if control.stop.load(Ordering::SeqCst) => break,
            // A kick that's a pause request: loop back to the pause check.
            Ok(VcpuExit::Intr) => continue,
            Ok(VcpuExit::FailEntry(reason, cpu)) => {
                return Err(VmError::Backend(format!(
                    "KVM fail entry: reason={reason:#x} cpu={cpu}",
                )))
            }
            Ok(VcpuExit::InternalError) => {
                return Err(VmError::Backend("KVM internal error exit".into()))
            }
            Ok(other) => {
                return Err(VmError::Backend(format!(
                    "unexpected KVM vCPU exit: {other:?}",
                )))
            }
            Err(err) if err.errno() == EINTR && control.stop.load(Ordering::SeqCst) => break,
            Err(err) if err.errno() == EINTR => continue,
            Err(err) => return Err(VmError::Backend(format!("KVM_RUN failed: {err}"))),
        }
    }
    Ok(())
}

/// Capture the vCPU's state and park until the controller resumes or stops.
/// Runs on the vCPU thread (the sole owner of `vcpu`); the controller drives
/// it via `control.pause` + a kick signal and collects the state from the
/// slot.
#[cfg(feature = "kvm")]
fn pause_and_capture(vcpu: &VcpuFd, control: &VcpuControl, msr_indices: &[u32]) {
    let captured = vmstate::VcpuState::capture(vcpu, msr_indices).map_err(|e| e.to_string());
    let mut slot = control.slot.lock().expect("vcpu pause slot poisoned");
    slot.captured = Some(captured);
    slot.parked = true;
    control.cvar.notify_all();
    while !slot.resume && !control.stop.load(Ordering::SeqCst) {
        slot = control.cvar.wait(slot).expect("vcpu pause slot poisoned");
    }
    slot.parked = false;
    slot.resume = false;
    slot.captured = None;
    control.pause.store(false, Ordering::SeqCst);
}

#[cfg(feature = "kvm")]
fn handle_io_out(port: u16, data: &[u8], serial_output: &Arc<Mutex<Vec<u8>>>) -> VmResult<()> {
    if port == SERIAL_PORT_BASE {
        static SERIAL_STDERR: OnceLock<bool> = OnceLock::new();
        let serial_stderr = SERIAL_STDERR.get_or_init(|| {
            std::env::var_os("NANOVM_SERIAL_STDERR").is_some_and(|value| {
                !matches!(value.to_str(), Some("") | Some("0") | Some("false"))
            })
        });
        if *serial_stderr {
            let _ = std::io::stderr().lock().write_all(data);
        }
        serial_output
            .lock()
            .map_err(|_| VmError::Backend("vm-kvm: serial output mutex poisoned".into()))?
            .extend_from_slice(data);
        let mut stdout = io::stdout().lock();
        stdout
            .write_all(data)
            .and_then(|_| stdout.flush())
            .map_err(|e| VmError::Backend(format!("write serial output: {e}")))?;
    }
    Ok(())
}

#[cfg(feature = "kvm")]
fn handle_io_in(port: u16, data: &mut [u8]) {
    data.fill(0);
    if data.is_empty() {
        return;
    }
    match port {
        port if port == SERIAL_PORT_BASE + 5 => data[0] = 0x60,
        port if port == SERIAL_PORT_BASE + 2 => data[0] = 0x01,
        _ => {}
    }
}

/// Dump the whole guest RAM to a snapshot memory image: a
/// [`snapshot::BackingFileHeader`] followed by zero padding to
/// [`snapshot::MEMORY_DATA_OFFSET`] (so the page data is page-aligned in the
/// file and can be `mmap(MAP_PRIVATE)`-ed directly on restore — the
/// foundation of fork-many CoW).
#[cfg(feature = "kvm")]
fn dump_memory(guest_mem: &GuestMemoryMmap, mem_bytes: u64, path: &Path) -> VmResult<()> {
    let page_count = mem_bytes / PAGE_SIZE;
    let header = snapshot::BackingFileHeader::new(PAGE_SIZE as u32, page_count)
        .map_err(|e| VmError::Backend(format!("vm-kvm: snapshot memory header: {e}")))?;
    let mut file = File::create(path)
        .map_err(|e| VmError::Backend(format!("vm-kvm: create memory image: {e}")))?;
    file.write_all(&header.to_bytes())
        .map_err(|e| VmError::Backend(format!("vm-kvm: write memory header: {e}")))?;
    // Pad header → MEMORY_DATA_OFFSET so the page data is page-aligned.
    let pad_len = snapshot::MEMORY_DATA_OFFSET as usize - snapshot::BACKING_HDR_LEN;
    file.write_all(&vec![0u8; pad_len])
        .map_err(|e| VmError::Backend(format!("vm-kvm: write memory header pad: {e}")))?;
    let mut buf = vec![0u8; 1 << 20];
    let mut off = 0u64;
    while off < mem_bytes {
        let n = ((mem_bytes - off) as usize).min(buf.len());
        guest_mem
            .read_slice(&mut buf[..n], GuestAddress(off))
            .map_err(|e| VmError::Backend(format!("vm-kvm: read guest memory: {e}")))?;
        file.write_all(&buf[..n])
            .map_err(|e| VmError::Backend(format!("vm-kvm: write memory image: {e}")))?;
        off += n as u64;
    }
    Ok(())
}

/// Build a guest-memory view that lazily reads pages from `path` and
/// copies-on-write on the first guest store: `mmap(MAP_PRIVATE, fd, …)` on
/// the memory image. Multiple forks of the same snapshot share their
/// unmodified pages via the kernel's page cache and only diverge for
/// pages they actually dirty — the unit-economics win.
#[cfg(feature = "kvm")]
fn cow_guest_memory(dir: &Path, manifest: &Manifest) -> VmResult<GuestMemoryMmap> {
    // Map the same descriptor whose header and length were validated.
    let file = open_snapshot_memory(dir, manifest)?;
    let mem_bytes = manifest.memory_bytes;
    let mem_len = usize::try_from(mem_bytes)
        .map_err(|_| VmError::Backend("vm-kvm: snapshot memory size overflows usize".into()))?;
    let file_offset = FileOffset::new(file, snapshot::MEMORY_DATA_OFFSET);
    // PRIVATE so guest writes CoW into the fork's own anonymous pages.
    // NORESERVE matches vm-memory's anonymous default (no overcommit reservation).
    let region = MmapRegion::build(
        Some(file_offset),
        mem_len,
        libc::PROT_READ | libc::PROT_WRITE,
        libc::MAP_NORESERVE | libc::MAP_PRIVATE,
    )
    .map_err(|e| VmError::Backend(format!("vm-kvm: mmap snapshot memory: {e}")))?;
    let region = GuestRegionMmap::new(region, GuestAddress(0))
        .ok_or_else(|| VmError::Backend("vm-kvm: build guest region failed".into()))?;
    GuestMemoryMmap::from_regions(vec![region])
        .map_err(|e| VmError::Backend(format!("vm-kvm: build guest memory: {e}")))
}

/// Milliseconds since the UNIX epoch, or 0 if the clock is before it.
#[cfg(feature = "kvm")]
fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(feature = "kvm")]
fn join_vcpu_thread(vcpu: KvmVcpuThread) -> VmResult<String> {
    match vcpu.handle.join() {
        Ok(Ok(())) => Ok(String::new()),
        Ok(Err(err)) => Ok(err.to_string()),
        Err(_) => Err(VmError::Backend("vm-kvm: vCPU thread panicked".into())),
    }
}

#[cfg(feature = "kvm")]
static KICK_SIGNAL_INIT: OnceLock<Result<c_int, String>> = OnceLock::new();

#[cfg(feature = "kvm")]
fn vcpu_kick_signal() -> VmResult<c_int> {
    KICK_SIGNAL_INIT
        .get_or_init(|| {
            let signal = libc::SIGRTMIN();
            register_signal_handler(signal, handle_vcpu_kick)
                .map_err(|e| format!("register vCPU kick signal handler: {e}"))?;
            Ok(signal)
        })
        .clone()
        .map_err(VmError::Backend)
}

#[cfg(feature = "kvm")]
extern "C" fn handle_vcpu_kick(_: c_int, _: *mut siginfo_t, _: *mut c_void) {}

#[cfg(not(feature = "kvm"))]
fn unsupported() -> VmError {
    VmError::Unsupported("vm-kvm: build without the `kvm` feature")
}

#[cfg(feature = "kvm")]
const SERIAL_PORT_BASE: u16 = 0x3f8;
/// Guest-physical base of the virtio-MMIO vsock device register
/// window. Chosen well above guest RAM (≤128 MiB here) in the
/// PCI-hole area, so accesses miss every memory slot and KVM
/// delivers them as MMIO exits. Matches the `virtio_mmio.device=`
/// cmdline param `from_config` appends.
#[cfg(feature = "kvm")]
const VSOCK_MMIO_BASE: u64 = 0xd000_0000;
/// Size of the vsock device's MMIO register window (one page; the
/// register block + config space fit well within 0x1000).
#[cfg(feature = "kvm")]
const VSOCK_MMIO_SIZE: u64 = 0x1000;
/// IRQ (GSI) the vsock device raises. Advertised to the guest via
/// the `virtio_mmio.device=` cmdline param.
#[cfg(feature = "kvm")]
const VSOCK_MMIO_IRQ: u32 = 5;
/// Host-side port the guest agent connects out to. The connection
/// table accepts `Request`s addressed here.
#[cfg(feature = "kvm")]
const VSOCK_HOST_PORT: u32 = 1024;
/// Receive-buffer credit the host advertises to the guest per
/// connection (the `buf_alloc` in our control packets).
#[cfg(feature = "kvm")]
const VSOCK_DEFAULT_BUF_ALLOC: u32 = 64 * 1024;
/// Guest page size. Used to page-align the initramfs load address.
#[cfg(feature = "kvm")]
const PAGE_SIZE: u64 = 0x1000;
#[cfg(feature = "kvm")]
const BOOT_STACK_POINTER: u64 = 0x8ff0;
#[cfg(feature = "kvm")]
const CMDLINE_START: u64 = 0x20_000;
#[cfg(feature = "kvm")]
const ZERO_PAGE_START: u64 = 0x7000;
#[cfg(feature = "kvm")]
const HIMEM_START: u64 = 0x10_0000;
/// Offset of the 64-bit entry point (`startup_64`) from the start of
/// the protected-mode kernel in a bzImage. The Linux x86 boot
/// protocol places the 32-bit entry (`startup_32`) at offset 0 and
/// the 64-bit entry at offset 0x200 (see
/// `arch/x86/boot/compressed/head_64.S`). Since vm-kvm hands the
/// vCPU to KVM already in long mode, we must enter at `startup_64`,
/// not `startup_32` — `linux-loader` returns the load base in
/// `kernel_load`, so we add this offset ourselves.
#[cfg(feature = "kvm")]
const BZIMAGE_64BIT_ENTRY_OFFSET: u64 = 0x200;
#[cfg(feature = "kvm")]
const SYSTEM_MEM_START: u64 = 0x9fc00;
#[cfg(feature = "kvm")]
const SYSTEM_MEM_SIZE: u64 = HIMEM_START - SYSTEM_MEM_START;
#[cfg(feature = "kvm")]
const KVM_TSS_ADDRESS: u64 = 0xfffb_d000;
#[cfg(feature = "kvm")]
const KERNEL_BOOT_FLAG_MAGIC: u16 = 0xaa55;
#[cfg(feature = "kvm")]
const KERNEL_HDR_MAGIC: u32 = 0x5372_6448;
#[cfg(feature = "kvm")]
const KERNEL_LOADER_OTHER: u8 = 0xff;
#[cfg(feature = "kvm")]
const KERNEL_MIN_ALIGNMENT_BYTES: u32 = 0x0100_0000;
#[cfg(feature = "kvm")]
const E820_RAM: u32 = 1;
#[cfg(feature = "kvm")]
const E820_RESERVED: u32 = 2;
#[cfg(feature = "kvm")]
const BOOT_GDT_OFFSET: u64 = 0x500;
#[cfg(feature = "kvm")]
const BOOT_IDT_OFFSET: u64 = 0x520;
#[cfg(feature = "kvm")]
const PML4_START: u64 = 0x9000;
#[cfg(feature = "kvm")]
const PDPTE_START: u64 = 0xa000;
#[cfg(feature = "kvm")]
const PDE_START: u64 = 0xb000;
#[cfg(feature = "kvm")]
const EFER_LMA: u64 = 0x400;
#[cfg(feature = "kvm")]
const EFER_LME: u64 = 0x100;
#[cfg(feature = "kvm")]
const X86_CR0_PE: u64 = 0x1;
#[cfg(feature = "kvm")]
const X86_CR0_ET: u64 = 0x10;
#[cfg(feature = "kvm")]
const X86_CR0_PG: u64 = 0x8000_0000;
#[cfg(feature = "kvm")]
const X86_CR4_PAE: u64 = 0x20;

#[cfg(feature = "kvm")]
fn gdt_entry(flags: u16, base: u32, limit: u32) -> u64 {
    ((u64::from(base) & 0xff00_0000) << 32)
        | ((u64::from(flags) & 0x0000_f0ff) << 40)
        | ((u64::from(limit) & 0x000f_0000) << 32)
        | ((u64::from(base) & 0x00ff_ffff) << 16)
        | (u64::from(limit) & 0x0000_ffff)
}

#[cfg(feature = "kvm")]
fn get_base(entry: u64) -> u64 {
    ((entry & 0xff00_0000_0000_0000) >> 32)
        | ((entry & 0x0000_00ff_0000_0000) >> 16)
        | ((entry & 0x0000_0000_ffff_0000) >> 16)
}

#[cfg(feature = "kvm")]
fn get_limit(entry: u64) -> u32 {
    let limit =
        ((((entry) & 0x000f_0000_0000_0000) >> 32) | ((entry) & 0x0000_0000_0000_ffff)) as u32;
    if get_g(entry) == 0 {
        limit
    } else {
        (limit << 12) | 0x0fff
    }
}

#[cfg(feature = "kvm")]
fn get_g(entry: u64) -> u8 {
    ((entry & 0x0080_0000_0000_0000) >> 55) as u8
}

#[cfg(feature = "kvm")]
fn get_db(entry: u64) -> u8 {
    ((entry & 0x0040_0000_0000_0000) >> 54) as u8
}

#[cfg(feature = "kvm")]
fn get_l(entry: u64) -> u8 {
    ((entry & 0x0020_0000_0000_0000) >> 53) as u8
}

#[cfg(feature = "kvm")]
fn get_avl(entry: u64) -> u8 {
    ((entry & 0x0010_0000_0000_0000) >> 52) as u8
}

#[cfg(feature = "kvm")]
fn get_p(entry: u64) -> u8 {
    ((entry & 0x0000_8000_0000_0000) >> 47) as u8
}

#[cfg(feature = "kvm")]
fn get_dpl(entry: u64) -> u8 {
    ((entry & 0x0000_6000_0000_0000) >> 45) as u8
}

#[cfg(feature = "kvm")]
fn get_s(entry: u64) -> u8 {
    ((entry & 0x0000_1000_0000_0000) >> 44) as u8
}

#[cfg(feature = "kvm")]
fn get_type(entry: u64) -> u8 {
    ((entry & 0x0000_0f00_0000_0000) >> 40) as u8
}

#[cfg(feature = "kvm")]
fn kvm_segment_from_gdt(entry: u64, table_index: u8) -> kvm_segment {
    kvm_segment {
        base: get_base(entry),
        limit: get_limit(entry),
        selector: u16::from(table_index) * 8,
        type_: get_type(entry),
        present: get_p(entry),
        dpl: get_dpl(entry),
        db: get_db(entry),
        s: get_s(entry),
        l: get_l(entry),
        g: get_g(entry),
        avl: get_avl(entry),
        padding: 0,
        unusable: if get_p(entry) == 0 { 1 } else { 0 },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "kvm")]
    #[test]
    fn fork_notification_negotiates_the_clock_without_accepting_a_short_reseed() {
        use proto::{RequestBody, ResponseBody};
        let plain = ResponseBody::EntropyMixed { bytes: 32 };
        assert_eq!(
            fork_notification(plain, 32, "id").unwrap(),
            RequestBody::NotifyFork {
                fork_id: "id".into()
            }
        );
        let timed = ResponseBody::EntropyMixedNeedsClock { bytes: 32 };
        assert!(matches!(fork_notification(timed, 32, "id").unwrap(),
            RequestBody::NotifyForkAt { fork_id, unix_ms } if fork_id == "id" && unix_ms > 0));
        for reply in [
            ResponseBody::EntropyMixed { bytes: 1 },
            ResponseBody::EntropyMixedNeedsClock { bytes: 1 },
            ResponseBody::ForkNotified,
        ] {
            assert!(fork_notification(reply, 32, "id").is_err());
        }
    }

    #[cfg(feature = "kvm")]
    #[test]
    fn fork_notification_ids_do_not_depend_on_vm_counters() {
        let a = new_fork_id().unwrap();
        let b = new_fork_id().unwrap();
        assert_ne!(a, b);
        for id in [a, b] {
            let suffix = id.strip_prefix("nanovm-fork-").unwrap();
            assert_eq!(suffix.len(), 32);
            assert!(suffix.bytes().all(|b| b.is_ascii_hexdigit()));
        }
    }

    #[test]
    fn preflight_refuses_seal_without_vsock() {
        // Mirrors the config nanovm-fork-bench and any `VmConfig::default()`
        // caller gets today: seal required, no vsock. Regression guard
        // for the PR 429 hole the "Verify real KVM on the laptop"
        // thread reported on main 1538c83.
        let err = require_fork_entropy_seal_preflight(true, false, false)
            .expect_err("seal=true, vsock=absent must fail");
        assert!(
            matches!(err, vm_core::VmError::Backend(_)),
            "error must be VmError::Backend to keep the Err arm of \
             g4_fork_entropy_seal_boot.rs matching; got {err:?}"
        );
        let s = err.to_string();
        assert!(s.contains("vsock_cid"), "error must name vsock_cid: {s}");
        assert!(
            s.contains("require_fork_entropy_seal"),
            "error must name the opt-out: {s}"
        );
    }

    #[test]
    fn preflight_allows_seal_with_vsock() {
        require_fork_entropy_seal_preflight(true, false, true)
            .expect("seal=true, vsock=present must succeed");
    }

    #[test]
    fn preflight_allows_opt_out_without_vsock() {
        // Lab-harness opt-out — keeps nanovm-jvm-bench, snapshot
        // boot tests etc green when they deliberately set
        // `require_fork_entropy_seal = false`.
        require_fork_entropy_seal_preflight(false, false, false)
            .expect("seal=false, vsock=absent must succeed (lab opt-out)");
    }

    #[test]
    fn preflight_allows_opt_out_with_vsock() {
        require_fork_entropy_seal_preflight(false, false, true)
            .expect("seal=false, vsock=present must succeed");
    }

    #[test]
    fn preflight_refuses_fork_hook_without_vsock() {
        // The WaitForForkHookDone RPC is delivered over vsock; a
        // producer that asks for the gate but ships no vsock
        // backend is a config bug. Must fail closed at create_vm /
        // restore time, not open the port-forward on stale
        // userspace entropy.
        let err = require_fork_entropy_seal_preflight(false, true, false)
            .expect_err("expect_fork_hook=true, vsock=absent must fail");
        assert!(matches!(err, vm_core::VmError::Backend(_)));
        let s = err.to_string();
        assert!(s.contains("fork-hook"), "error must name fork-hook: {s}");
        assert!(s.contains("vsock_cid"), "error must name vsock_cid: {s}");
        assert!(
            s.contains("expect_fork_hook"),
            "error must name the opt-out field: {s}"
        );
    }

    #[test]
    fn preflight_allows_fork_hook_with_vsock() {
        require_fork_entropy_seal_preflight(true, true, true)
            .expect("seal=true, expect_fork_hook=true, vsock=present must succeed");
    }

    #[test]
    fn rewrite_config_for_fork_restore_regenerates_sandbox_id() {
        let mut cfg = vm_core::VmConfig {
            sandbox_id: Some("inherited_from_snapshot".into()),
            ..vm_core::VmConfig::default()
        };
        let before = cfg.sandbox_id.clone();
        rewrite_config_for_fork_restore(&mut cfg);
        let after = cfg.sandbox_id.clone();
        assert!(after.is_some(), "fork must still have a sandbox_id");
        assert_ne!(
            before, after,
            "fork must get a fresh id, not the snapshot's id"
        );
        let mut cfg2 = vm_core::VmConfig {
            sandbox_id: before.clone(),
            ..vm_core::VmConfig::default()
        };
        rewrite_config_for_fork_restore(&mut cfg2);
        assert_ne!(
            after, cfg2.sandbox_id,
            "two forks of one snapshot must have distinct sandbox_ids"
        );
    }

    #[test]
    fn rewrite_config_for_fork_restore_leaves_none_as_none() {
        let mut cfg = vm_core::VmConfig {
            sandbox_id: None,
            ..vm_core::VmConfig::default()
        };
        rewrite_config_for_fork_restore(&mut cfg);
        assert!(cfg.sandbox_id.is_none());
    }

    #[test]
    fn rewrite_config_for_fork_restore_resets_network_policy_to_default() {
        use std::net::Ipv4Addr;
        use vm_core::{AllowedDestination, GuestNetworkPolicy};
        let mut cfg = vm_core::VmConfig {
            network_policy: GuestNetworkPolicy {
                allow_destinations: vec![AllowedDestination::Ipv4Cidr {
                    addr: Ipv4Addr::new(1, 2, 3, 4),
                    prefix: 32,
                    ports: vec![],
                }],
                blocked_ports: vec![25],
                ..GuestNetworkPolicy::default()
            },
            ..vm_core::VmConfig::default()
        };
        rewrite_config_for_fork_restore(&mut cfg);
        let d = GuestNetworkPolicy::default();
        assert_eq!(cfg.network_policy.allow_destinations, d.allow_destinations);
        assert_eq!(cfg.network_policy.blocked_ports, d.blocked_ports);
    }

    #[test]
    fn rewrite_config_for_fork_restore_zeroes_host_ports() {
        use vm_core::PortForward;
        let mut cfg = vm_core::VmConfig {
            port_forwards: vec![PortForward {
                guest_port: 80,
                host_address: "127.0.0.1".to_owned(),
                host_port: 42000,
            }],
            ..vm_core::VmConfig::default()
        };
        rewrite_config_for_fork_restore(&mut cfg);
        assert_eq!(cfg.port_forwards[0].host_port, 0);
    }

    #[test]
    #[cfg(all(feature = "kvm", unix))]
    fn snapshot_state_adopt_preserves_shared_inode_when_possible() {
        use std::os::unix::fs::MetadataExt;

        let root = std::env::temp_dir().join(format!(
            "nanovm-link-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).expect("create test directory");
        let source = root.join("memory.cow");
        let target = root.join("adopted-memory.cow");
        std::fs::write(&source, b"snapshot state").expect("write source");

        hard_link_or_copy(&source, &target).expect("adopt snapshot file");

        assert_eq!(
            std::fs::read(&target).expect("read adopted state"),
            b"snapshot state"
        );
        assert_eq!(
            std::fs::metadata(&source).expect("source metadata").ino(),
            std::fs::metadata(&target).expect("target metadata").ino()
        );
        std::fs::remove_dir_all(root).expect("remove test directory");
    }

    #[test]
    #[cfg(all(feature = "kvm", unix))]
    fn restore_rechecks_page_size_and_length_before_mapping() {
        let dir = std::env::temp_dir().join(format!(
            "nvm-geometry-{}-{}",
            std::process::id(),
            VmId::next()
        ));
        std::fs::create_dir(&dir).unwrap();
        let m = Manifest::new(1, 65536, 4096, 1);
        let file = m.backing_file_path(&dir);
        for (size, pages, expected) in [(65536, 1, "disagrees"), (4096, 16, "truncated")] {
            std::fs::write(
                &file,
                BackingFileHeader::new(size, pages).unwrap().to_bytes(),
            )
            .unwrap();
            let err = cow_guest_memory(&dir, &m).unwrap_err();
            assert!(err.to_string().contains(expected), "{err}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(all(feature = "kvm", unix))]
    fn reject_foreign_state_before_touching_backing_files() {
        let legacy = Manifest::new(7, 4096, 4096, 1);
        validate_platform(&legacy).unwrap();
        validate_platform(&legacy.clone().with_architecture(Architecture::X86_64)).unwrap();
        let foreign = legacy.clone().with_architecture(Architecture::Aarch64);
        let err = validate_adoptable_snapshot(Path::new("no-backing-file"), &foreign).unwrap_err();
        assert!(err.to_string().contains("foreign snapshot architecture"));
        for (size, page, cpus) in [
            (0, 4096, 1),
            (4097, 4096, 1),
            (65536, 65536, 1),
            (4096, 4096, 2),
            (1 << 63, 4096, 1),
        ] {
            assert!(validate_platform(&Manifest::new(7, size, page, cpus)).is_err());
        }
    }

    #[test]
    #[cfg(all(feature = "kvm", unix))]
    fn adopt_rejects_snapshot_missing_kvm_state_before_copy() {
        let dir = std::env::temp_dir().join(format!(
            "nanovm-adopt-validation-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("create snapshot directory");
        let manifest = Manifest::new(7, 4096, 4096, 1);
        manifest.write_to_dir(&dir).expect("write manifest");

        let error = validate_adoptable_snapshot(&dir, &manifest).unwrap_err();
        assert!(
            error.to_string().contains("memory backing"),
            "unexpected error: {error}"
        );
        std::fs::remove_dir_all(dir).expect("remove snapshot directory");
    }

    #[test]
    #[cfg(not(feature = "kvm"))]
    fn all_methods_return_unsupported_without_kvm_feature() {
        let hv = KvmHypervisor::new();
        assert!(matches!(
            hv.create_vm(&VmConfig::default()).unwrap_err(),
            VmError::Unsupported(_)
        ));
        assert!(matches!(
            hv.start(VmId(1)).unwrap_err(),
            VmError::Unsupported(_)
        ));
        assert!(matches!(
            hv.stop(VmId(1)).unwrap_err(),
            VmError::Unsupported(_)
        ));
        assert!(matches!(
            hv.state(VmId(1)).unwrap_err(),
            VmError::Unsupported(_)
        ));
        assert!(matches!(
            hv.snapshot(VmId(1)).unwrap_err(),
            VmError::Unsupported(_)
        ));
        assert!(matches!(
            hv.restore(SnapshotId(1)).unwrap_err(),
            VmError::Unsupported(_)
        ));
        assert!(matches!(
            hv.destroy(VmId(1)).unwrap_err(),
            VmError::Unsupported(_)
        ));
        assert!(matches!(
            hv.list_vms().unwrap_err(),
            VmError::Unsupported(_)
        ));
        assert!(matches!(
            hv.list_snapshots().unwrap_err(),
            VmError::Unsupported(_)
        ));
        assert!(matches!(
            hv.delete_snapshot(SnapshotId(1)).unwrap_err(),
            VmError::Unsupported(_)
        ));
        assert!(matches!(
            hv.snapshot_meta(SnapshotId(1)).unwrap_err(),
            VmError::Unsupported(_)
        ));
        assert!(matches!(
            hv.vm_meta(VmId(1)).unwrap_err(),
            VmError::Unsupported(_)
        ));
        assert!(matches!(
            hv.exec_in_guest(
                VmId(1),
                GuestExecRequest {
                    program: "echo".into(),
                    args: vec![],
                    cwd: None,
                    env: vec![],
                    timeout_ms: None,
                }
            )
            .unwrap_err(),
            VmError::Unsupported(_)
        ));
        assert!(matches!(
            hv.write_file(VmId(1), "/tmp/x".into(), vec![], 0o644)
                .unwrap_err(),
            VmError::Unsupported(_)
        ));
        assert!(matches!(
            hv.read_file(VmId(1), "/tmp/x".into()).unwrap_err(),
            VmError::Unsupported(_)
        ));
    }

    #[cfg(feature = "kvm")]
    #[test]
    fn tsc_frequency_is_added_once_and_yields_to_the_caller() {
        let mut plan = KvmBootPlan::from_config(&VmConfig::default()).expect("plan");
        plan.set_tsc_khz(1_600_000).expect("set");
        plan.set_tsc_khz(1_700_000).expect("set again");
        let cmdline = plan.cmdline_string().expect("cmdline");
        assert!(cmdline.contains("tsc_early_khz=1600000"), "{cmdline}");
        assert!(!cmdline.contains("1700000"), "{cmdline}");
    }

    #[cfg(feature = "kvm")]
    #[test]
    fn boot_plan_derives_memory_and_cmdline() {
        let plan = KvmHypervisor::boot_plan(&VmConfig {
            memory_mib: 64,
            cmdline: "foo=bar".into(),
            ..VmConfig::default()
        })
        .expect("boot plan");
        let cmdline = plan.cmdline.as_cstring().expect("cmdline CString");
        let cmdline = cmdline.to_str().expect("utf-8 cmdline");
        assert_eq!(plan.memory_size_bytes(), 64 * 1024 * 1024);
        assert_eq!(plan.kernel_load_addr, GuestAddress(0x20_0000));
        assert!(plan.initrd_load_addr.is_none());
        assert!(cmdline.contains("console=ttyS0"));
        assert!(cmdline.contains("reboot=k"));
        assert!(cmdline.contains("foo=bar"));
    }

    #[cfg(feature = "kvm")]
    #[test]
    fn configure_linux_boot_writes_zero_page_and_e820() {
        let plan = KvmHypervisor::boot_plan(&VmConfig {
            memory_mib: 64,
            ..VmConfig::default()
        })
        .expect("boot plan");
        let cmdline_size = plan.cmdline_size().expect("cmdline size");
        configure_linux_boot(
            &plan.guest_mem,
            Some(setup_header::default()),
            GuestAddress(CMDLINE_START),
            cmdline_size,
            None,
        )
        .expect("boot params");
        let params: boot_params = plan
            .guest_mem
            .read_obj(GuestAddress(ZERO_PAGE_START))
            .expect("read zero page");
        let boot_flag = params.hdr.boot_flag;
        let header = params.hdr.header;
        let cmd_line_ptr = params.hdr.cmd_line_ptr;
        let header_cmdline_size = params.hdr.cmdline_size;
        let e820_entries = params.e820_entries;
        let entry0_addr = params.e820_table[0].addr;
        let entry0_type = params.e820_table[0].type_;
        let entry1_addr = params.e820_table[1].addr;
        let entry1_type = params.e820_table[1].type_;
        let entry2_addr = params.e820_table[2].addr;
        let entry2_type = params.e820_table[2].type_;
        assert_eq!(boot_flag, KERNEL_BOOT_FLAG_MAGIC);
        assert_eq!(header, KERNEL_HDR_MAGIC);
        assert_eq!(cmd_line_ptr, CMDLINE_START as u32);
        assert_eq!(header_cmdline_size, cmdline_size as u32);
        assert_eq!(e820_entries, 3);
        assert_eq!(entry0_addr, 0);
        assert_eq!(entry0_type, E820_RAM);
        assert_eq!(entry1_addr, SYSTEM_MEM_START);
        assert_eq!(entry1_type, E820_RESERVED);
        assert_eq!(entry2_addr, HIMEM_START);
        assert_eq!(entry2_type, E820_RAM);
    }

    #[cfg(feature = "kvm")]
    #[test]
    fn create_vm_requires_kernel_path() {
        let hv = match KvmHypervisor::new() {
            Ok(hv) => hv,
            Err(err) => {
                assert!(err.to_string().contains("/dev/kvm"));
                return;
            }
        };
        let err = hv.create_vm(&VmConfig::default()).unwrap_err();
        assert!(err.to_string().contains("kernel path is required"));
    }
}
