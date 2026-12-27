//! `nanovm-jvm-bench` — snapshot / fork latency benchmark for the
//! Petclinic Milestone-1 prototype.
//!
//! Boots the Java rootfs (produced by `tools/java-rootfs/build.sh`)
//! as an initramfs guest, waits for the in-guest warmup driver to
//! emit `NANOVM_PETCLINIC_READY` on the serial console, snapshots
//! the guest, then forks the snapshot N times and measures the
//! per-fork "time to a ready guest" latency.
//!
//! ## Cold vs warm snapshot
//!
//! The bench supports three modes via `--snapshot-at`:
//!
//! - **`warm`** (default) — snapshot AFTER the ready marker. Each
//!   restored fork is instantly serving; the reported latency is just
//!   the `restore()` cost. This is the marketing number.
//!
//! - **`cold`** — snapshot as soon as the guest kernel finishes boot
//!   (before the ready marker). Each forked child still has to
//!   complete Spring context init + warmup after the restore, so the
//!   reported latency is `restore()` + wait-for-marker in the child.
//!   Verifies that the fork mechanism preserves an in-progress JVM
//!   heap correctly.
//!
//! - **`both`** — do both runs back-to-back, print a side-by-side
//!   comparison. Uses two snapshots on the same golden VM.
//!
//! ## Build
//!
//! The bench needs `/dev/kvm` at run time, the `kvm` feature at
//! compile time, a JVM-capable Linux bzImage, and a Java initramfs.
//! One-time prerequisites:
//!
//!     # JVM-capable kernel (adds virtio-net, TCP/IP, tmpfs,
//!     # HW_RANDOM, cgroups, HIGH_RES_TIMERS, SMP on top of the
//!     # tiny vm-kvm test kernel):
//!     KERNEL_PROFILE=jvm tools/kernel/build-tiny-kernel.sh
//!
//!     # Java rootfs (Debian slim + Oracle JDK 21 + Spring
//!     # Petclinic single-jar, packed as initramfs):
//!     SKIP_EXT4=1 tools/java-rootfs/build.sh
//!
//! Then run the bench:
//!
//!     cargo run -p bench --release --features kvm --bin nanovm-jvm-bench -- \
//!         --kernel     tools/kernel/cache/bzImage-jvm \
//!         --initramfs  tools/java-rootfs/cache/initramfs.cpio.gz \
//!         --memory-mib 2048 \
//!         --snapshot-at both \
//!         --forks 20
//!
//! Without `--features kvm` the binary builds (so it lands in the
//! default workspace checks) but refuses to run — same posture as
//! `nanovm-fork-bench`.
//!
//! ## Why not `tools/kvm-images/cache/vmlinux`?
//!
//! `tools/kvm-images/fetch.sh` downloads Firecracker's hello-vmlinux,
//! which is an **ELF `vmlinux`**, not a bzImage. The vm-kvm loader
//! parses the bzImage boot protocol and rejects the ELF with
//! "Invalid bzImage". Use `tools/kernel/cache/bzImage-jvm` instead
//! (produced by the `KERNEL_PROFILE=jvm` build above).

#[cfg(not(feature = "kvm"))]
fn main() {
    eprintln!(
        "nanovm-jvm-bench: build with --features kvm, e.g. \
         `cargo run -p bench --release --features kvm --bin nanovm-jvm-bench`",
    );
    std::process::exit(2);
}

#[cfg(feature = "kvm")]
mod inner {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use anyhow::{anyhow, bail, Context, Result};
    use clap::{Parser, ValueEnum};
    use vm_core::{Hypervisor, SnapshotId, VmConfig, VmId};
    use vm_kvm::KvmHypervisor;

    use crate::probe_http_until_200;

    // `serial_output` is a KVM-specific helper, not part of the
    // `Hypervisor` trait, so every function that needs to read guest
    // console output takes `&KvmHypervisor` (concrete) rather than
    // `&dyn Hypervisor`. Everything else could use the trait, but
    // there's no other backend in scope here, so the whole binary
    // stays on the concrete type for simplicity.

    /// The exact console marker `warmup.sh` emits when Spring Boot is
    /// warmed and ready. Any change here MUST match the guest side —
    /// see `tools/java-rootfs/warmup.sh`.
    const READY_MARKER: &str = "NANOVM_PETCLINIC_READY";

    /// Cold-snapshot synchronisation marker. Emitted by `warmup.sh`
    /// AFTER it confirms the JVM's TCP socket at :8080 is open,
    /// which is a kernel-observable state ("JVM has execve'd,
    /// Spring init is in progress"). The earlier
    /// `[init] launching JVM` shell echo cannot be used for cold
    /// synchronisation because it prints before `fork()+execve()` of
    /// `java` returns — snapshotting on that marker would capture
    /// nondeterministic guest state (shell mid-fork, mid-execve, or
    /// mid-init-of-JVM). See `tools/java-rootfs/warmup.sh` header.
    const COLD_MARKER: &str = "NANOVM_PETCLINIC_COLD";

    #[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
    pub(crate) enum SnapshotAt {
        Cold,
        Warm,
        Both,
    }

    #[derive(Parser, Debug)]
    #[command(
        version,
        about = "Measure Petclinic snapshot/fork latency (cold vs warm)"
    )]
    pub(crate) struct Args {
        /// Path to a bzImage Linux kernel.
        #[arg(long, env = "NANOVM_TEST_KERNEL")]
        pub kernel: PathBuf,

        /// Path to the Petclinic initramfs (from
        /// `tools/java-rootfs/build.sh` — the `.cpio.gz` under
        /// `cache/`, not the ext4).
        #[arg(long, env = "NANOVM_TEST_PETCLINIC_INITRAMFS")]
        pub initramfs: PathBuf,

        /// Guest memory (MiB). The initramfs unpacks to ~450 MiB in
        /// guest RAM; Petclinic wants ~1 GiB heap; the kernel +
        /// slack eat the rest. 2048 is comfortable, less than 1536
        /// starts hitting OOM.
        #[arg(long, default_value_t = 2048)]
        pub memory_mib: u64,

        /// Number of measured forks per snapshot mode.
        #[arg(long, default_value_t = 20)]
        pub forks: usize,

        /// Which snapshot(s) to bench.
        #[arg(long, value_enum, default_value_t = SnapshotAt::Warm)]
        pub snapshot_at: SnapshotAt,

        /// Warmup fork count discarded from statistics (the first
        /// restore off a fresh snapshot pays page-cache costs the
        /// rest don't).
        #[arg(long, default_value_t = 3)]
        pub warmup: usize,

        /// Seconds to wait for the guest to reach `COLD_MARKER`
        /// (needed for `--snapshot-at cold` and, indirectly, `both`).
        ///
        /// Default 180 s: on a slow reference host (1.6 GHz
        /// Broadwell, 1 vCPU), Spring Petclinic cold-start takes
        /// 30-60 s just to bind :8080. The first in-house run
        /// (Nov 16 session) timed out at the earlier 30 s default
        /// before Spring was ready. Guest-side `warmup.sh` matches
        /// this default for `COLD_WAIT_SECS`.
        #[arg(long, default_value_t = 180)]
        pub cold_marker_secs: u64,

        /// Seconds to wait for the guest to reach `READY_MARKER`
        /// (needed for `--snapshot-at warm` and `both`; also used as
        /// the per-fork "wait for ready" cap in `cold` mode).
        #[arg(long, default_value_t = 120)]
        pub warmup_secs: u64,

        /// Print every Nth fork's latency for visibility.
        #[arg(long, default_value_t = 5)]
        pub progress_every: usize,

        /// Optional directory that receives one serial-console dump per
        /// forked guest (`<phase>-<idx>.log`). Intended for the real-KVM
        /// G4 verification procedure (`docs/java-fork-entropy-verify.md`)
        /// where the probe application prints bytes to stdout that the
        /// verifier later greps. Left unset, the bench dumps nothing.
        #[arg(long)]
        pub serial_dump_dir: Option<PathBuf>,

        /// Keep each fork alive for this many seconds after it has
        /// reached `READY_MARKER`, instead of tearing it down right
        /// after the latency measurement. Lets the G4 verifier reach
        /// the fork's probe HTTP endpoint from the host before the
        /// guest is destroyed. 0 (default) keeps the previous
        /// tear-down-immediately behaviour.
        #[arg(long, default_value_t = 0)]
        pub hold_fork_secs: u64,

        /// Optional HTTP URL to probe after each fork's restore to
        /// measure the real "time to first HTTP 200" (not just the
        /// serial marker). Expects the URL to be reachable from the
        /// host — i.e. a `virtio-net-smoltcp` port proxy is in play.
        /// Timeout is 30 s per probe. Left unset (default), no HTTP
        /// probing happens and behaviour is identical to earlier
        /// bench runs.
        #[arg(long)]
        pub wait_http: Option<String>,

        /// Sleep this many milliseconds between snapshot creation
        /// and the very first fork of each phase. Default 0 (no
        /// delay). Used to diagnose slow first-fork reseed: if the
        /// first reseed_rpc stays slow at e.g. 30 s delay, the cost
        /// is first-touch memory work; if it drops, the snapshot
        /// was still being written to disk or the golden VM was
        /// competing for the host.
        #[arg(long, default_value_t = 0)]
        pub pre_fork_delay_ms: u64,
    }

    pub(crate) fn run() -> Result<()> {
        let args = Args::parse();
        if args.forks == 0 {
            bail!("--forks must be > 0");
        }
        // Guard against overflow when a caller passes wild values like
        // --forks usize::MAX --warmup 1. Well below the memory allocs
        // the loop would need would blow up first, but arithmetic
        // panic is a worse failure mode than a clean bail.
        args.forks
            .checked_add(args.warmup)
            .ok_or_else(|| anyhow!("--forks + --warmup overflowed usize"))?;
        if !args.kernel.exists() {
            bail!("kernel not found: {}", args.kernel.display());
        }
        if !args.initramfs.exists() {
            bail!("initramfs not found: {}", args.initramfs.display());
        }

        println!(
            "nanovm-jvm-bench: kernel={} initramfs={} memory={} MiB forks={} mode={:?}",
            args.kernel.display(),
            args.initramfs.display(),
            args.memory_mib,
            args.forks,
            args.snapshot_at,
        );

        let hv = Arc::new(KvmHypervisor::new().context("open /dev/kvm")?);

        // Boot the golden VM. Every subsequent early-return uses
        // `TeardownGuard` so the golden VM + any snapshots taken so
        // far get cleaned up even when a wait times out or a restore
        // fails — a `--snapshot-at both` run that fails after the
        // cold snapshot but before the warm one would otherwise
        // leave hundreds of MiB of memory.cow behind under
        // `/tmp/nanovm-snapshots/`.
        let cfg = VmConfig {
            vcpus: 1,
            memory_mib: args.memory_mib,
            kernel: Some(args.kernel.clone()),
            initrd: Some(args.initramfs.clone()),
            cmdline: "console=ttyS0,115200 panic=-1 rdinit=/sbin/init".into(),
            // The Java rootfs now carries `nanovm-agent`, so the
            // engine's post-fork entropy seal (default on) can be
            // delivered on every fork. Setting `vsock_cid` here is
            // what makes the engine actually run `ReseedEntropy` +
            // `NotifyFork` on the restored guest; leaving it None
            // would now be refused by the engine (PR #429). CID 3
            // is the first guest CID; the agent connects out to
            // host CID 2 on port 1024.
            vsock_cid: Some(3),
            // `expect_fork_hook` stays off here until phase 3
            // lands the Spring Boot starter / Java rootfs side
            // that writes `/run/nanovm/fork_hook_done` after
            // `SecureRandomReseeder.onFork` returns. With the
            // flag on and no writer, every fork would time out
            // on `WaitForForkHookDone` and `restore()` would fail
            // closed. See `docs/fork-entropy-design.md` §7 and
            // the ordering note on PR #448.
            ..VmConfig::default()
        };
        let golden = hv.create_vm(&cfg).context("create golden VM")?;
        let mut teardown = TeardownGuard::new(Arc::clone(&hv), golden.id);
        hv.start(golden.id).context("start golden VM")?;

        let result = run_phases(&hv, &args, &mut teardown);
        // `TeardownGuard` drops here whether `run_phases` succeeded
        // or errored; it destroys the golden VM and deletes any
        // snapshots the guard was told about.
        drop(teardown);
        result
    }

    /// Everything from cold-marker wait through the warm-phase bench.
    /// Kept as its own function so the `TeardownGuard` in `run` can
    /// clean up on any early return, including intermediate failures
    /// like a warmup timeout after the cold snapshot has been written.
    fn run_phases(hv: &KvmHypervisor, args: &Args, teardown: &mut TeardownGuard) -> Result<()> {
        let golden_id = teardown.vm;
        let need_cold = matches!(args.snapshot_at, SnapshotAt::Cold | SnapshotAt::Both);
        let need_warm = matches!(args.snapshot_at, SnapshotAt::Warm | SnapshotAt::Both);

        // Wait for the cold-synchronisation marker.
        wait_for_marker(hv, golden_id, COLD_MARKER, args.cold_marker_secs)
            .context("wait for cold marker (JVM TCP socket open)")?;

        let cold_snap = if need_cold {
            let t = Instant::now();
            let s = hv
                .snapshot(golden_id)
                .context("cold snapshot of golden VM")?;
            teardown.snapshots.push(s);
            println!(
                "nanovm-jvm-bench: COLD snapshot taken ({s}, {} ms)",
                t.elapsed().as_millis()
            );
            Some(s)
        } else {
            None
        };

        // Continue the golden VM until Spring is warm.
        let warm_snap = if need_warm {
            wait_for_marker(hv, golden_id, READY_MARKER, args.warmup_secs)
                .context("wait for ready marker on golden VM")?;
            let t = Instant::now();
            let s = hv
                .snapshot(golden_id)
                .context("warm snapshot of golden VM")?;
            teardown.snapshots.push(s);
            println!(
                "nanovm-jvm-bench: WARM snapshot taken ({s}, {} ms)",
                t.elapsed().as_millis()
            );
            Some(s)
        } else {
            None
        };

        let serial_dump_dir = args.serial_dump_dir.as_deref();
        if let Some(dir) = serial_dump_dir {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("create serial-dump dir {}", dir.display()))?;
        }

        let cold_stats = if let Some(snap) = cold_snap {
            Some(bench_snapshot(
                hv,
                snap,
                "COLD",
                args.forks,
                args.warmup,
                args.progress_every,
                args.warmup_secs,
                /* wait_ready_in_fork */ true,
                serial_dump_dir,
                args.hold_fork_secs,
                args.wait_http.as_deref(),
                args.pre_fork_delay_ms,
            )?)
        } else {
            None
        };

        let warm_stats = if let Some(snap) = warm_snap {
            Some(bench_snapshot(
                hv,
                snap,
                "WARM",
                args.forks,
                args.warmup,
                args.progress_every,
                args.warmup_secs,
                /* wait_ready_in_fork */ false,
                serial_dump_dir,
                args.hold_fork_secs,
                args.wait_http.as_deref(),
                args.pre_fork_delay_ms,
            )?)
        } else {
            None
        };

        if let (Some(c), Some(w)) = (cold_stats.as_ref(), warm_stats.as_ref()) {
            print_comparison(c, w);
        }
        Ok(())
    }

    /// RAII cleanup for the golden VM and any snapshots taken off it.
    /// Dropping the guard finalises the VM (stop + destroy) and
    /// removes each snapshot from the local snapshot store — best
    /// effort, we don't want teardown errors to mask a real earlier
    /// error the caller is propagating.
    struct TeardownGuard {
        hv: Arc<KvmHypervisor>,
        vm: VmId,
        snapshots: Vec<SnapshotId>,
    }

    impl TeardownGuard {
        fn new(hv: Arc<KvmHypervisor>, vm: VmId) -> Self {
            Self {
                hv,
                vm,
                snapshots: Vec::new(),
            }
        }
    }

    impl Drop for TeardownGuard {
        fn drop(&mut self) {
            finalize(&self.hv, self.vm);
            for s in self.snapshots.drain(..) {
                let _ = self.hv.delete_snapshot(s);
            }
        }
    }

    /// One snapshot's fork loop. Each fork is timed twice:
    /// `restore_lat` is the raw `hv.restore()` cost (the honest
    /// fork-cost metric), and `total_lat` adds the per-fork wait
    /// for `READY_MARKER` when `wait_ready_in_fork` is true. For
    /// warm forks the two are identical; for cold forks the guest
    /// still has to redo its warmup after the restore, so the
    /// delta is the guest-side JIT warmup time.
    ///
    /// Returns a [`PhasePair`] carrying both PhaseStats so the
    /// final cross-phase summary can present the honest restore-
    /// cost comparison alongside the time-to-ready comparison.
    #[allow(clippy::too_many_arguments)]
    fn bench_snapshot(
        hv: &KvmHypervisor,
        snap: SnapshotId,
        label: &str,
        forks: usize,
        warmup: usize,
        progress_every: usize,
        wait_ready_secs: u64,
        wait_ready_in_fork: bool,
        serial_dump_dir: Option<&Path>,
        hold_fork_secs: u64,
        wait_http: Option<&str>,
        pre_fork_delay_ms: u64,
    ) -> Result<PhasePair> {
        println!("\n=== {label} phase: {forks} measured forks (+{warmup} warmup) ===",);

        let total_iters = forks + warmup;
        let mut restore_samples: Vec<Duration> = Vec::with_capacity(forks);
        let mut total_samples: Vec<Duration> = Vec::with_capacity(forks);
        let phase_start = Instant::now();

        for i in 0..total_iters {
            if i == 0 && pre_fork_delay_ms > 0 {
                eprintln!(
                    "  {label} pre-fork-delay-ms={pre_fork_delay_ms} (sleeping before first fork)"
                );
                std::thread::sleep(Duration::from_millis(pre_fork_delay_ms));
            }
            let t = Instant::now();
            let fork = hv
                .restore(snap)
                .with_context(|| format!("{label} fork #{i} restore"))?;
            let restore_lat = t.elapsed();

            let total_lat = if wait_ready_in_fork {
                wait_for_marker(hv, fork.id, READY_MARKER, wait_ready_secs)
                    .with_context(|| format!("{label} fork #{i} wait for ready"))?;
                t.elapsed()
            } else {
                restore_lat
            };

            if i >= warmup {
                restore_samples.push(restore_lat);
                total_samples.push(total_lat);
            }
            if let Some(url) = wait_http {
                match probe_http_until_200(url, Duration::from_secs(30)) {
                    Ok(elapsed) => {
                        eprintln!("  {label} fork #{i} http_200_us={}", elapsed.as_micros())
                    }
                    Err(e) => eprintln!("  {label} fork #{i} http probe failed: {e:#}"),
                }
            }
            if hold_fork_secs > 0 {
                // Hold this fork alive long enough for the G4 verifier
                // (an external process on the host) to hit its probe
                // HTTP endpoint and record `/dev/urandom` + fork_id
                // before we destroy the VM.
                std::thread::sleep(Duration::from_secs(hold_fork_secs));
            }
            // Dump the serial AFTER the hold so the per-fork log
            // captures everything the guest wrote while alive —
            // including the entropy probe's NANOVM_ENTROPY_PROBE
            // lines, which print ~hundreds of ms after `fork_id
            // updated` and were being cut off when the dump ran
            // before the hold.
            if let Some(dir) = serial_dump_dir {
                if let Err(e) = dump_serial(hv, fork.id, dir, label, i) {
                    eprintln!("  {label} fork #{i} serial dump failed: {e:#}");
                }
            }
            finalize(hv, fork.id);

            if progress_every > 0 && (i + 1) % progress_every == 0 {
                eprintln!(
                    "  {label} {}/{}: restore={:?} total={:?}",
                    i + 1,
                    total_iters,
                    restore_lat,
                    total_lat,
                );
            }
        }

        let total = phase_start.elapsed();
        let restore_stats = PhaseStats::from_samples(
            format!("{label} (restore only — honest fork cost)"),
            restore_samples,
            total,
        );
        let total_stats = PhaseStats::from_samples(
            format!("{label} (restore + wait-for-ready)"),
            total_samples,
            total,
        );
        restore_stats.print_report();
        total_stats.print_report();
        Ok(PhasePair {
            restore: restore_stats,
            total: total_stats,
        })
    }

    /// Pair of per-phase statistics: the raw `restore()` cost and
    /// the time to a ready guest. `warm`-mode phases have the two
    /// identical by construction (the guest is already ready at
    /// snapshot time, so `wait_for_marker` returns immediately);
    /// `cold`-mode phases have `total` > `restore` by the guest's
    /// JIT warmup time.
    pub(crate) struct PhasePair {
        restore: PhaseStats,
        total: PhaseStats,
    }

    /// Write the current serial transcript of `vm` to
    /// `<dir>/<label>-<idx>.log`. Best-effort: used only by the real-KVM
    /// G4 verification procedure and silently skipped if the serial
    /// backend returns an error.
    fn dump_serial(
        hv: &KvmHypervisor,
        vm: VmId,
        dir: &Path,
        label: &str,
        idx: usize,
    ) -> Result<()> {
        let bytes = hv
            .serial_output(vm)
            .with_context(|| format!("read serial output for vm {}", vm.0))?;
        let path = dir.join(format!("{}-{idx}.log", label.to_ascii_lowercase()));
        std::fs::write(&path, bytes)
            .with_context(|| format!("write serial dump {}", path.display()))?;
        Ok(())
    }

    /// Poll the guest's serial output until `marker` appears or the
    /// deadline passes. Returns Ok(()) when the marker is seen.
    /// Fails fast if the guest state transitions to Stopped mid-wait
    /// (guest kernel panic or clean shutdown from PID 1 exiting) so
    /// the caller doesn't burn `max_secs` on a dead VM.
    fn wait_for_marker(hv: &KvmHypervisor, vm: VmId, marker: &str, max_secs: u64) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(max_secs);
        loop {
            // Propagate serial-read errors instead of swallowing them
            // as empty output — a persistent `serial_output` error
            // used to look identical to "marker just hasn't appeared
            // yet" and hide real backend problems.
            let bytes = hv
                .serial_output(vm)
                .with_context(|| format!("read serial output for vm {}", vm.0))?;
            let s = String::from_utf8_lossy(&bytes);
            if s.contains(marker) {
                return Ok(());
            }
            // Detect a dead guest early. `state` returns the
            // last-observed lifecycle state; anything but Running
            // means the marker will never appear.
            let state = hv.state(vm).ok();
            if matches!(state, Some(vm_core::VmState::Stopped)) {
                return Err(anyhow!(
                    "guest {} transitioned to Stopped before marker {marker:?}\n\
                     serial tail (last 4 KiB):\n{}",
                    vm.0,
                    tail(&s, 4096),
                ));
            }
            if Instant::now() >= deadline {
                return Err(anyhow!(
                    "guest never emitted marker {marker:?} within {max_secs}s\n\
                     serial tail (last 4 KiB):\n{}",
                    tail(&s, 4096),
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Last `≤ n` bytes of `s`, aligned to a UTF-8 char boundary.
    /// Slicing `&s[s.len()-n..]` directly can panic when the target
    /// byte offset lands in the middle of a multibyte codepoint (say,
    /// an em-dash from the guest's warmup log). `is_char_boundary`
    /// checks the offset; if it's mid-codepoint we walk forward to
    /// the next boundary. Worst-case walk is 3 bytes (UTF-8 code
    /// points are at most 4 bytes).
    fn tail(s: &str, n: usize) -> &str {
        if s.len() <= n {
            return s;
        }
        let mut start = s.len() - n;
        while start < s.len() && !s.is_char_boundary(start) {
            start += 1;
        }
        &s[start..]
    }

    /// Best-effort teardown; a leftover error here shouldn't tank
    /// the whole bench run — the OS reclaims the guest memory
    /// anyway on process exit.
    fn finalize(hv: &KvmHypervisor, id: VmId) {
        let _ = hv.stop(id);
        let _ = hv.destroy(id);
    }

    #[derive(Debug)]
    pub(crate) struct PhaseStats {
        label: String,
        n: usize,
        p50: Duration,
        p95: Duration,
        p99: Duration,
        min: Duration,
        max: Duration,
        mean: Duration,
        total: Duration,
    }

    impl PhaseStats {
        fn from_samples(label: String, mut samples: Vec<Duration>, total: Duration) -> Self {
            samples.sort();
            let n = samples.len();
            let min = samples.first().copied().unwrap_or(Duration::ZERO);
            let max = samples.last().copied().unwrap_or(Duration::ZERO);
            let mean = if n == 0 {
                Duration::ZERO
            } else {
                samples.iter().sum::<Duration>() / (n as u32)
            };
            Self {
                label,
                n,
                p50: percentile(&samples, 0.50),
                p95: percentile(&samples, 0.95),
                p99: percentile(&samples, 0.99),
                min,
                max,
                mean,
                total,
            }
        }

        fn print_report(&self) {
            println!("--- {} results ---", self.label);
            println!("  n:      {}", self.n);
            println!("  total:  {:?}", self.total);
            println!("  p50:    {:?}", self.p50);
            println!("  p95:    {:?}", self.p95);
            println!("  p99:    {:?}", self.p99);
            println!("  min:    {:?}", self.min);
            println!("  max:    {:?}", self.max);
            println!("  mean:   {:?}", self.mean);
        }
    }

    fn percentile(sorted: &[Duration], p: f64) -> Duration {
        if sorted.is_empty() {
            return Duration::ZERO;
        }
        let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
        sorted[idx.min(sorted.len() - 1)]
    }

    fn print_comparison(cold: &PhasePair, warm: &PhasePair) {
        // Section 1: honest fork cost. This is the apples-to-apples
        // restore()-only comparison — warm and cold measure the same
        // thing, so a near-1.0× speedup here is CORRECT and important.
        // It proves the MAP_PRIVATE fork mechanism costs the same
        // regardless of guest-side state at snapshot time.
        println!("\n=== cold vs warm — honest fork cost (restore only) ===");
        println!("| metric | cold | warm | speedup |");
        println!("|--------|------|------|---------|");
        let row = |name: &str, c: Duration, w: Duration| {
            let speedup = if w.as_nanos() > 0 {
                c.as_secs_f64() / w.as_secs_f64()
            } else {
                0.0
            };
            println!("| {name:<6} | {c:?} | {w:?} | {speedup:.2}x |");
        };
        row("p50", cold.restore.p50, warm.restore.p50);
        row("p95", cold.restore.p95, warm.restore.p95);
        row("p99", cold.restore.p99, warm.restore.p99);
        row("mean", cold.restore.mean, warm.restore.mean);
        println!(
            "\nnote: both columns measure `hv.restore()` wall-clock only. \
             This is the honest fork-mechanism cost; expect ~1x speedup \
             because the fork itself is the same MAP_PRIVATE operation \
             regardless of snapshot age."
        );

        // Section 2: time-to-ready (what a product user actually sees).
        // Here the speedup IS large because the warm snapshot captures
        // a JIT-warmed JVM — the forked child is immediately serving.
        // The cold snapshot captures the JVM just after it bound :8080,
        // so each forked child redoes 30 s of JIT warmup before READY.
        println!("\n=== cold vs warm — time-to-ready (product metric) ===");
        println!("| metric | cold | warm | speedup |");
        println!("|--------|------|------|---------|");
        let row2 = |name: &str, c: Duration, w: Duration| {
            let speedup = if w.as_nanos() > 0 {
                c.as_secs_f64() / w.as_secs_f64()
            } else {
                0.0
            };
            println!("| {name:<6} | {c:?} | {w:?} | {speedup:.1}x |");
        };
        row2("p50", cold.total.p50, warm.total.p50);
        row2("p95", cold.total.p95, warm.total.p95);
        row2("p99", cold.total.p99, warm.total.p99);
        row2("mean", cold.total.mean, warm.total.mean);
        println!(
            "\nnote: time-to-ready = `hv.restore()` + wait-for-{READY_MARKER}. \
             Warm snapshots signal READY immediately on restore; cold \
             snapshots force each forked child to rerun the 30 s JIT \
             warmup loop. The huge speedup is the SNAPSHOT-STATE value, \
             not the fork-mechanism value. Both are real but measure \
             different things."
        );
    }
}

#[cfg(feature = "kvm")]
fn main() -> anyhow::Result<()> {
    inner::run()
}

/// Minimal "wait for HTTP 200" probe. Uses the blocking `reqwest`
/// client so the bench loop stays sync and single-threaded. Polls at
/// 5 ms cadence until 200, a non-transient HTTP status, or the
/// deadline — whichever first. Returns the wall-clock from the start
/// of the probe. Diagnostic-only: a failure (timeout, connection
/// reset) is logged by the caller, never breaks the fork loop.
#[cfg(feature = "kvm")]
fn probe_http_until_200(
    url: &str,
    deadline: std::time::Duration,
) -> anyhow::Result<std::time::Duration> {
    use std::time::Instant;
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .build()?;
    let start = Instant::now();
    loop {
        match client.get(url).send() {
            Ok(resp) if resp.status().as_u16() == 200 => return Ok(start.elapsed()),
            Ok(_) | Err(_) => {
                if start.elapsed() >= deadline {
                    anyhow::bail!("http probe {url}: no 200 within {deadline:?}");
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }
}
