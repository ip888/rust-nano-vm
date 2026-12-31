//! Host-side networking plumbing for the TAP+nftables egress
//! datapath.
//!
//! See `docs/egress-datapath-design.md` for the design. This module
//! owns the *sequence* and *ordering* of host commands that create,
//! verify and tear down a sandbox's network namespace footprint; it
//! does not touch real root-privileged state here. Instead the
//! steps go through a [`HostCommandRunner`] trait, so unit tests
//! can inject a recorder that captures every command and its
//! arguments while production uses [`SystemCommandRunner`] (shells
//! out via `std::process::Command`).
//!
//! # Lifecycle contract
//!
//! A successful [`NetworkSandbox::create`] guarantees — **before
//! returning Ok** — that:
//!
//! 1. `nft -f -` with the generated ruleset succeeded. The
//!    ruleset matches the interface by name (`iifname "<iface>"`)
//!    which works even when the interface does not exist yet, so
//!    the policy is live before any packet can be forwarded.
//! 2. `ip tuntap add dev <iface> mode tap` succeeded.
//! 3. `ip link set <iface> up` succeeded. By the time the link is
//!    up, step 1's rules are already matching.
//! 4. steps 1–3 had no partial failure that left state on the host.
//!
//! The order matters. Bringing the link up *before* the rules are
//! loaded would open a window during which the guest's packets
//! leave the host-side TAP with no policy; loading the rules first
//! closes it.
//!
//! If any step fails, the module runs the tear-down of whatever
//! state previous steps installed, so the caller sees a clean
//! "nothing was changed" error. This is the "must not start with
//! networking if rules failed to load" rule from the design.
//!
//! On teardown, the inverse ordering applies:
//!
//! 1. `ip link set <iface> down` — packets stop egressing the
//!    interface first.
//! 2. `ip link del <iface>` — remove the kernel interface.
//! 3. `nft delete table …` — remove the policy last, so no packet
//!    ever gets out through this iface while the rules are gone.
//!
//! On `Drop`, teardown runs unconditionally. A failure in Drop is
//! logged (there is no return channel) and leaves at most orphan
//! resources; the control plane sweeps those at the next start by
//! enumerating `nvt-*` interfaces and `nanovm_*` nft tables itself
//! (listing stdout is not routed through [`HostCommandRunner`]) and
//! passing the names to [`reap_orphans_from_lists`].
//!
//! # Privilege model
//!
//! Every command in this module needs `CAP_NET_ADMIN` (`ip
//! tuntap`, `ip link`, `nft -f -`). This module is called from the
//! control plane / VMM parent process, **before** the jailer
//! execve's into the VM worker. The parent process still has
//! `CAP_NET_ADMIN` at that point; the worker does not. Strangers'
//! code runs inside KVM under the jailed worker's UID with no net
//! capabilities, so a compromised guest cannot call these commands
//! even if it manages to escape KVM into the worker process.
//!
//! The TAP file descriptor is opened by the parent (requires
//! `CAP_NET_ADMIN`), then passed to the worker through the usual
//! fd-passing / jailer plumbing. Once the worker starts, the fd is
//! already open — no privileged syscall is needed inside the
//! worker.
//!
//! # No unsafe
//!
//! `#![forbid(unsafe_code)]` on the whole crate. Shelling out is
//! the only privilege-touching path and is behind
//! `SystemCommandRunner` — tests inject a recorder with zero
//! process spawns.

use std::fmt;

use crate::net_policy::GuestNetworkPolicy;
use crate::nftables_ruleset::{destroy_ruleset, generate_ruleset, RulesetError, SandboxTableName};

/// One invocation of an external command (e.g. `ip`, `nft`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    /// Program name (e.g. `"ip"`, `"nft"`). No shell interpretation.
    pub program: String,
    /// Arguments after `argv[0]`.
    pub argv: Vec<String>,
    /// Optional stdin payload.
    pub stdin: Option<String>,
}

/// Runs a [`Command`]. Returns `Ok(())` on exit code 0, an error
/// otherwise. Implementers must not interpret arguments as shell
/// metacharacters — pass them verbatim to `std::process::Command`.
pub trait HostCommandRunner: Send + Sync + fmt::Debug {
    /// Execute `cmd`. Exit-code non-zero or spawn failure must
    /// return an error.
    fn run(&self, cmd: &Command) -> Result<(), NetSetupError>;
}

/// Error from setup or teardown of the sandbox's networking.
#[derive(Debug)]
pub enum NetSetupError {
    /// A shell-out failed.
    CommandFailed {
        /// The command that failed.
        command: String,
        /// Exit status or signal description.
        status: String,
        /// Collected stderr snippet.
        stderr: String,
    },
    /// The generator rejected the inputs.
    Ruleset(RulesetError),
    /// The supplied sandbox id was not acceptable.
    InvalidSandboxId(String),
}

impl fmt::Display for NetSetupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CommandFailed {
                command,
                status,
                stderr,
            } => write!(
                f,
                "network setup command {command:?} failed ({status}): {stderr}"
            ),
            Self::Ruleset(e) => write!(f, "nft ruleset: {e}"),
            Self::InvalidSandboxId(id) => write!(f, "invalid sandbox id: {id:?}"),
        }
    }
}

impl std::error::Error for NetSetupError {}

impl From<RulesetError> for NetSetupError {
    fn from(e: RulesetError) -> Self {
        Self::Ruleset(e)
    }
}

/// Production runner — spawns `std::process::Command` and waits.
#[derive(Debug, Default)]
pub struct SystemCommandRunner;

impl HostCommandRunner for SystemCommandRunner {
    fn run(&self, cmd: &Command) -> Result<(), NetSetupError> {
        use std::io::Write;
        use std::process::{Command as StdCommand, Stdio};

        let mut c = StdCommand::new(&cmd.program);
        c.args(&cmd.argv);
        if cmd.stdin.is_some() {
            c.stdin(Stdio::piped());
        }
        c.stdout(Stdio::null());
        c.stderr(Stdio::piped());
        let mut child = c.spawn().map_err(|e| NetSetupError::CommandFailed {
            command: format!("{} {}", cmd.program, cmd.argv.join(" ")),
            status: format!("spawn: {e}"),
            stderr: String::new(),
        })?;
        if let Some(payload) = &cmd.stdin {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(payload.as_bytes());
            }
        }
        let output = child
            .wait_with_output()
            .map_err(|e| NetSetupError::CommandFailed {
                command: format!("{} {}", cmd.program, cmd.argv.join(" ")),
                status: format!("wait: {e}"),
                stderr: String::new(),
            })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();
            return Err(NetSetupError::CommandFailed {
                command: format!("{} {}", cmd.program, cmd.argv.join(" ")),
                status: output
                    .status
                    .code()
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "signal".into()),
                stderr: stderr.chars().take(4096).collect(),
            });
        }
        Ok(())
    }
}

/// Owns the host-side state for one sandbox's networking.
#[derive(Debug)]
pub struct NetworkSandbox {
    iface: String,
    table: SandboxTableName,
    runner: Box<dyn HostCommandRunner>,
    torn_down: bool,
}

impl NetworkSandbox {
    /// Build and activate the sandbox's host networking. Runs:
    /// `ip tuntap add`, `ip link set up`, `nft -f -`. Any failure
    /// rolls earlier steps back before returning the error.
    pub fn create(
        policy: &GuestNetworkPolicy,
        sandbox_id: &str,
        runner: Box<dyn HostCommandRunner>,
    ) -> Result<Self, NetSetupError> {
        let table = SandboxTableName::new(sandbox_id)
            .ok_or_else(|| NetSetupError::InvalidSandboxId(sandbox_id.to_owned()))?;
        // Prefix is 4 bytes so a sandbox_id of up to 11 bytes
        // (Linux IFNAMSIZ=16, minus 1 for NUL) still fits. The
        // ruleset generator's `validate_iface` enforces the ≤15
        // byte cap on the whole name below; callers that supply a
        // longer id get a clean error before any command runs.
        let iface = format!("nvt-{sandbox_id}");
        let ruleset = generate_ruleset(policy, &table, &iface)?;

        // Step 1: load the nftables rules first. `iifname "<iface>"`
        // is a runtime string match; the rules load even when the
        // interface does not exist yet. Doing this first closes the
        // "link up, no policy" window.
        let step_nft = Command {
            program: "nft".into(),
            argv: vec!["-f".into(), "-".into()],
            stdin: Some(ruleset),
        };
        runner.run(&step_nft)?;

        // Step 2: create the TAP interface.
        let step_tap = Command {
            program: "ip".into(),
            argv: vec![
                "tuntap".into(),
                "add".into(),
                "dev".into(),
                iface.clone(),
                "mode".into(),
                "tap".into(),
            ],
            stdin: None,
        };
        if let Err(e) = runner.run(&step_tap) {
            // `ip tuntap add` can leave a partially-created device
            // behind if it fails late (e.g. between device registration
            // and name assignment). Try a defensive `ip link del`
            // before clearing the rules — failure is ignored because
            // the common case is "no device was created".
            let _ = runner.run(&Command {
                program: "ip".into(),
                argv: vec!["link".into(), "del".into(), iface.clone()],
                stdin: None,
            });
            let _ = runner.run(&Command {
                program: "nft".into(),
                argv: vec!["-f".into(), "-".into()],
                stdin: Some(destroy_ruleset(&table)),
            });
            return Err(e);
        }

        // Step 3: bring the interface up. The rules are already
        // loaded, so there is no window with policy-free packets.
        let step_up = Command {
            program: "ip".into(),
            argv: vec!["link".into(), "set".into(), iface.clone(), "up".into()],
            stdin: None,
        };
        if let Err(e) = runner.run(&step_up) {
            // Roll back: delete the interface, then the rules.
            let _ = runner.run(&Command {
                program: "ip".into(),
                argv: vec!["link".into(), "del".into(), iface.clone()],
                stdin: None,
            });
            let _ = runner.run(&Command {
                program: "nft".into(),
                argv: vec!["-f".into(), "-".into()],
                stdin: Some(destroy_ruleset(&table)),
            });
            return Err(e);
        }

        // Step 4: optional bandwidth cap via `tc qdisc tbf`.
        // A token-bucket shaper on the host-side TAP is the simplest
        // way to cap guest-outbound bytes/sec: the kernel enforces
        // the limit without us needing to count in userspace. The
        // qdisc is removed by `ip link del` at teardown, so no
        // explicit cleanup is needed.
        if let Some(rate) = policy.bandwidth_bytes_per_sec {
            // tbf wants rate in bit/s. Burst ≈ max(2 × MTU, rate / 10)
            // keeps small packets flowing at line rate while still
            // capping sustained throughput. Latency 50ms = at most
            // 50ms of queued packets before drop.
            let rate_bits = rate.saturating_mul(8);
            let burst_bytes = core::cmp::max(3000u64, rate / 10);
            let step_tc = Command {
                program: "tc".into(),
                argv: vec![
                    "qdisc".into(),
                    "add".into(),
                    "dev".into(),
                    iface.clone(),
                    "root".into(),
                    "tbf".into(),
                    "rate".into(),
                    format!("{rate_bits}bit"),
                    "burst".into(),
                    format!("{burst_bytes}"),
                    "latency".into(),
                    "50ms".into(),
                ],
                stdin: None,
            };
            if let Err(e) = runner.run(&step_tc) {
                // Roll back everything: link down, link del, nft destroy.
                let _ = runner.run(&Command {
                    program: "ip".into(),
                    argv: vec!["link".into(), "set".into(), iface.clone(), "down".into()],
                    stdin: None,
                });
                let _ = runner.run(&Command {
                    program: "ip".into(),
                    argv: vec!["link".into(), "del".into(), iface.clone()],
                    stdin: None,
                });
                let _ = runner.run(&Command {
                    program: "nft".into(),
                    argv: vec!["-f".into(), "-".into()],
                    stdin: Some(destroy_ruleset(&table)),
                });
                return Err(e);
            }
        }

        Ok(Self {
            iface,
            table,
            runner,
            torn_down: false,
        })
    }

    /// The host-side TAP interface name.
    pub fn iface(&self) -> &str {
        &self.iface
    }

    /// Unconditional teardown. Safe to call once; subsequent calls
    /// are a no-op. Runs in inverse order of create:
    /// `ip link set <iface> down`, `ip link del <iface>`, then
    /// `nft delete table …`. Dropping the interface before the
    /// rules keeps every post-create packet subject to policy.
    pub fn teardown(&mut self) -> Result<(), NetSetupError> {
        if self.torn_down {
            return Ok(());
        }
        self.torn_down = true;

        let down = Command {
            program: "ip".into(),
            argv: vec![
                "link".into(),
                "set".into(),
                self.iface.clone(),
                "down".into(),
            ],
            stdin: None,
        };
        let del = Command {
            program: "ip".into(),
            argv: vec!["link".into(), "del".into(), self.iface.clone()],
            stdin: None,
        };
        let nft = Command {
            program: "nft".into(),
            argv: vec!["-f".into(), "-".into()],
            stdin: Some(destroy_ruleset(&self.table)),
        };

        // Never short-circuit: each later step runs even if an
        // earlier one failed, so we don't leak state on a partial
        // failure. The first error wins as the return value.
        let r1 = self.runner.run(&down);
        let r2 = self.runner.run(&del);
        let r3 = self.runner.run(&nft);
        r1.and(r2).and(r3)
    }
}

/// Scan the host for orphaned `nvt-*` TAP interfaces left over from
/// a previous nanovm run (e.g. after SIGKILL skipped Drop).
///
/// Reads `/proc/net/dev` — a per-netns kernel interface, so the
/// scan sees only the current netns's interfaces (unlike
/// `/sys/class/net`, whose sysfs mount is shared with the init
/// netns on most setups and would return the wrong answer under
/// `unshare -n`). No stdout capture through [`HostCommandRunner`]
/// is needed. The matching nftables table for each `nvt-<id>` is
/// `nanovm_<id>`; tables whose interface is already gone would be
/// missed here, but our contract says the two always exist
/// together, and the strict prefix check in
/// [`reap_orphans_from_lists`] prevents any mis-identification
/// from deleting unrelated state.
///
/// Returns `(tap_ifaces, nft_tables)`, ready to pass to
/// [`reap_orphans_from_lists`]. Interfaces created by the current
/// (still-live) process are included — the caller is responsible
/// for calling this **before** creating its own sandboxes, as the
/// documentation on [`reap_orphans_from_lists`] says.
#[cfg(target_os = "linux")]
pub fn scan_orphan_candidates() -> std::io::Result<(Vec<String>, Vec<String>)> {
    let content = std::fs::read_to_string("/proc/net/dev")?;
    let mut ifaces = Vec::new();
    let mut tables = Vec::new();
    for line in content.lines() {
        // `/proc/net/dev` format: two header lines, then one row per
        // interface in the form `   <name>: <stats...>`. Parse by
        // the colon separator.
        let Some((head, _)) = line.split_once(':') else {
            continue;
        };
        let name = head.trim();
        if !name.starts_with(IFACE_PREFIX) {
            continue;
        }
        let id = &name[IFACE_PREFIX.len()..];
        tables.push(format!("{TABLE_PREFIX}{id}"));
        ifaces.push(name.to_string());
    }
    Ok((ifaces, tables))
}

impl Drop for NetworkSandbox {
    fn drop(&mut self) {
        if !self.torn_down {
            if let Err(e) = self.teardown() {
                eprintln!("nanovm: network teardown failed on drop: {e}");
            }
        }
    }
}

/// Our owned prefix for TAP interfaces: everything created by
/// [`NetworkSandbox::create`] is `nvt-<sandbox_id>`.
pub const IFACE_PREFIX: &str = "nvt-";

/// Our owned prefix for nft tables: `nanovm_<sandbox_id>`, matching
/// [`crate::nftables_ruleset::SandboxTableName::table`].
pub const TABLE_PREFIX: &str = "nanovm_";

/// Generate a fresh sandbox id. **Server-side only.**
///
/// The id goes into the per-sandbox TAP name (`nvt-<id>`) and nft
/// table (`nanovm_<id>`), so it must match the generator's
/// alphabet (`[A-Za-z0-9_]`) and keep the iface name under
/// IFNAMSIZ-1 = 15 bytes (i.e. id ≤ 11 bytes).
///
/// The control plane **must never accept this from a customer**:
/// a customer-chosen id could collide with another tenant's live
/// sandbox and let them attach to each other's TAP fds. Keep it
/// internal.
///
/// Format: 11 lowercase hex chars (44 bits of entropy).
///
/// Primary source: `/dev/urandom` — 44 bits give a birthday
/// collision probability of ~1 in 2^22 at 1 million ids, which is
/// safe for the largest fleet we plan to run and survives a
/// control-plane restart (previous counter + 16-bit-nanos scheme
/// was weak across restarts: after a restart the counter is 0
/// again and `nanos % 65536` cycles every 65 microseconds, so a
/// birthday collision with an orphan from the pre-restart process
/// was likely within a few hundred new VMs).
///
/// Fallback: if `/dev/urandom` cannot be read (should not happen
/// on Linux hosts we target), combine a wall-clock nanosecond
/// sample with a process-local atomic counter. The orphan-cleanup
/// plus live-set check on startup is the second line of defence
/// against any collision that still slips through.
pub fn new_sandbox_id() -> String {
    use std::io::Read;
    let mut buf = [0u8; 6];
    let from_urandom = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf).map(|_| ()))
        .is_ok();
    let bits: u64 = if from_urandom {
        // Take all 48 bits read, mask to 44 (11 hex chars).
        let mut v: u64 = 0;
        for b in &buf {
            v = (v << 8) | u64::from(*b);
        }
        v & 0x0FFF_FFFF_FFFF
    } else {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::{SystemTime, UNIX_EPOCH};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        ((nanos & 0xFFFF) << 28) | (n & 0x0FFF_FFFF)
    };
    format!("{bits:011x}")
}

/// Variant of [`reap_orphans_from_lists`] that **skips** any name
/// whose id is in `live_sandbox_ids`. Used by the control plane's
/// crash-recovery path, where some of the TAPs/tables found by
/// [`scan_orphan_candidates`] belong to VMs the control plane has
/// re-adopted from its journal and that are still running. Deleting
/// those would silently kill a live tenant's networking.
///
/// A name is in use when stripping its prefix leaves an id that
/// appears in `live_sandbox_ids`. The prefix check and the live-set
/// check are both strict: a mis-supplied list cannot cause an
/// unrelated deletion.
///
/// Returns the count of successfully removed items.
pub fn reap_orphans_from_lists_excluding_live(
    runner: &dyn HostCommandRunner,
    tap_ifaces: &[String],
    nft_tables: &[String],
    live_sandbox_ids: &[String],
) -> usize {
    let is_live = |name: &str, prefix: &str| {
        name.strip_prefix(prefix)
            .map(|id| live_sandbox_ids.iter().any(|live| live == id))
            .unwrap_or(false)
    };
    let filtered_ifaces: Vec<String> = tap_ifaces
        .iter()
        .filter(|n| !is_live(n, IFACE_PREFIX))
        .cloned()
        .collect();
    let filtered_tables: Vec<String> = nft_tables
        .iter()
        .filter(|n| !is_live(n, TABLE_PREFIX))
        .cloned()
        .collect();
    reap_orphans_from_lists(runner, &filtered_ifaces, &filtered_tables)
}

/// Delete the given TAP interfaces (by name) and nft tables (by
/// full name), as long as every name starts with our prefix. Any
/// name outside the prefix is **ignored** rather than aborted, so
/// a mis-supplied list cannot be used to delete arbitrary host
/// state.
///
/// For the crash-recovery path, prefer
/// [`reap_orphans_from_lists_excluding_live`], which also skips
/// names belonging to VMs the control plane has re-adopted.
///
/// Returns the count of successfully removed items.
pub fn reap_orphans_from_lists(
    runner: &dyn HostCommandRunner,
    tap_ifaces: &[String],
    nft_tables: &[String],
) -> usize {
    let mut removed = 0usize;
    for name in tap_ifaces {
        if !name.starts_with(IFACE_PREFIX) {
            continue;
        }
        let cmd = Command {
            program: "ip".into(),
            argv: vec!["link".into(), "del".into(), name.clone()],
            stdin: None,
        };
        if runner.run(&cmd).is_ok() {
            removed += 1;
        }
    }
    for name in nft_tables {
        if !name.starts_with(TABLE_PREFIX) {
            continue;
        }
        let cmd = Command {
            program: "nft".into(),
            argv: vec!["delete".into(), "table".into(), "inet".into(), name.clone()],
            stdin: None,
        };
        if runner.run(&cmd).is_ok() {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Debug, Default)]
    struct Recorder {
        calls: Mutex<Vec<Command>>,
        fail_on: Mutex<Vec<String>>,
    }

    impl Recorder {
        fn new() -> Arc<Self> {
            Arc::new(Self::default())
        }
        /// Trip on commands whose argv **starts with** these
        /// whitespace-separated tokens. "link" matches both
        /// `link set …` and `link del …`; "link set" matches only
        /// the former, "link del" only the latter.
        fn fail_when_arg_is(&self, arg: &str) {
            self.fail_on.lock().unwrap().push(arg.to_string());
        }
        fn log(&self) -> Vec<Command> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl HostCommandRunner for Arc<Recorder> {
        fn run(&self, cmd: &Command) -> Result<(), NetSetupError> {
            self.calls.lock().unwrap().push(cmd.clone());
            let fail_on = self.fail_on.lock().unwrap().clone();
            for trip in &fail_on {
                let tokens: Vec<&str> = trip.split_whitespace().collect();
                let argv_prefix: Vec<&str> = cmd
                    .argv
                    .iter()
                    .take(tokens.len())
                    .map(|s| s.as_str())
                    .collect();
                if argv_prefix == tokens {
                    return Err(NetSetupError::CommandFailed {
                        command: format!("{} {trip}", cmd.program),
                        status: "1".into(),
                        stderr: "mock failure".into(),
                    });
                }
            }
            Ok(())
        }
    }

    #[test]
    fn create_loads_rules_before_link_up() {
        let r = Recorder::new();
        let _sb = NetworkSandbox::create(
            &GuestNetworkPolicy::default(),
            "abc123",
            Box::new(r.clone()),
        )
        .unwrap();
        let log = r.log();
        assert!(log.len() >= 3);
        // Order: nft load, then tap create, then link up. The
        // policy is live before the link is up — no packet can
        // leave the iface without matching the ruleset.
        assert_eq!(log[0].program, "nft");
        assert_eq!(log[0].argv, vec!["-f", "-"]);
        assert!(log[0].stdin.as_deref().unwrap().contains("add table"));
        assert_eq!(log[1].program, "ip");
        assert_eq!(log[1].argv[0..3], ["tuntap", "add", "dev"]);
        assert_eq!(log[2].program, "ip");
        assert_eq!(log[2].argv, vec!["link", "set", "nvt-abc123", "up"]);
    }

    #[test]
    fn create_fails_fast_when_nft_load_fails() {
        let r = Recorder::new();
        r.fail_when_arg_is("-f");
        let err = NetworkSandbox::create(
            &GuestNetworkPolicy::default(),
            "abc123",
            Box::new(r.clone()),
        )
        .expect_err("nft failure must bubble and keep the host clean");
        assert!(matches!(err, NetSetupError::CommandFailed { .. }));
        // No ip commands should have run — nft is step 1.
        let log = r.log();
        assert_eq!(log.len(), 1, "only the failing nft command ran");
        assert_eq!(log[0].program, "nft");
    }

    #[test]
    fn create_rolls_back_rules_when_tap_add_fails() {
        let r = Recorder::new();
        r.fail_when_arg_is("tuntap");
        let err = NetworkSandbox::create(
            &GuestNetworkPolicy::default(),
            "abc123",
            Box::new(r.clone()),
        )
        .expect_err("tap-add failure must bubble");
        assert!(matches!(err, NetSetupError::CommandFailed { .. }));
        let log = r.log();
        // Defensive `ip link del` runs between the failed tuntap add
        // and the nft rollback, in case tuntap left the kernel
        // interface partially created.
        let last = log.last().unwrap();
        assert_eq!(last.program, "nft");
        assert!(last.stdin.as_deref().unwrap().contains("destroy table"));
        let penultimate = &log[log.len() - 2];
        assert_eq!(penultimate.program, "ip");
        assert_eq!(penultimate.argv[0..2], ["link", "del"]);
    }

    #[test]
    fn create_rolls_back_rules_and_tap_when_link_up_fails() {
        let r = Recorder::new();
        r.fail_when_arg_is("link set");
        let err = NetworkSandbox::create(
            &GuestNetworkPolicy::default(),
            "abc123",
            Box::new(r.clone()),
        )
        .expect_err("link-up failure must bubble");
        assert!(matches!(err, NetSetupError::CommandFailed { .. }));
        let log = r.log();
        let n = log.len();
        assert_eq!(log[n - 2].program, "ip");
        assert_eq!(log[n - 2].argv[0..2], ["link", "del"]);
        assert_eq!(log[n - 1].program, "nft");
        assert!(log[n - 1]
            .stdin
            .as_deref()
            .unwrap()
            .contains("destroy table"));
    }

    #[test]
    fn teardown_runs_link_down_then_del_then_nft_delete() {
        let r = Recorder::new();
        let mut sb = NetworkSandbox::create(
            &GuestNetworkPolicy::default(),
            "abc123",
            Box::new(r.clone()),
        )
        .unwrap();
        sb.teardown().unwrap();
        let log = r.log();
        assert_eq!(log.len(), 6);
        assert_eq!(log[3].program, "ip");
        assert_eq!(log[3].argv, vec!["link", "set", "nvt-abc123", "down"]);
        assert_eq!(log[4].program, "ip");
        assert_eq!(log[4].argv, vec!["link", "del", "nvt-abc123"]);
        assert_eq!(log[5].program, "nft");
        assert!(log[5].stdin.as_deref().unwrap().contains("destroy table"));
    }

    #[test]
    fn teardown_runs_every_step_even_on_partial_failure() {
        let r = Recorder::new();
        let mut sb = NetworkSandbox::create(
            &GuestNetworkPolicy::default(),
            "abc123",
            Box::new(r.clone()),
        )
        .unwrap();
        r.fail_when_arg_is("link set");
        let _ = sb.teardown();
        let log = r.log();
        // 3 create + 3 teardown = 6; each teardown step attempted
        // regardless of earlier failures.
        assert_eq!(log.len(), 6);
    }

    #[test]
    fn teardown_is_idempotent() {
        let r = Recorder::new();
        let mut sb = NetworkSandbox::create(
            &GuestNetworkPolicy::default(),
            "abc123",
            Box::new(r.clone()),
        )
        .unwrap();
        sb.teardown().unwrap();
        let before = r.log().len();
        sb.teardown().unwrap();
        assert_eq!(r.log().len(), before);
    }

    #[test]
    fn drop_runs_teardown_when_not_already_torn_down() {
        let r = Recorder::new();
        {
            let _sb = NetworkSandbox::create(
                &GuestNetworkPolicy::default(),
                "abc123",
                Box::new(r.clone()),
            )
            .unwrap();
        }
        let log = r.log();
        assert_eq!(log.len(), 6);
        assert!(log[5].stdin.as_deref().unwrap().contains("destroy table"));
    }

    #[test]
    fn reap_orphans_from_lists_refuses_non_prefixed_names() {
        let r = Recorder::new();
        // Names outside our prefix must be ignored. This is the
        // "don't touch anything that isn't ours" guarantee.
        let n = reap_orphans_from_lists(
            &r.clone(),
            &["eth0".into(), "docker0".into(), "nvt-abc123".into()],
            &["filter".into(), "foo-table".into(), "nanovm_abc123".into()],
        );
        assert_eq!(n, 2);
        let log = r.log();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].program, "ip");
        assert_eq!(log[0].argv, vec!["link", "del", "nvt-abc123"]);
        assert_eq!(log[1].program, "nft");
        assert_eq!(
            log[1].argv,
            vec!["delete", "table", "inet", "nanovm_abc123"]
        );
    }

    #[test]
    fn reap_orphans_from_lists_counts_only_successes() {
        let r = Recorder::new();
        r.fail_when_arg_is("link del");
        let n = reap_orphans_from_lists(&r.clone(), &["nvt-aaa".into()], &["nanovm_bbb".into()]);
        assert_eq!(n, 1);
    }

    #[test]
    fn reap_excluding_live_skips_in_use_sandbox_networks() {
        let r = Recorder::new();
        let ifaces = vec!["nvt-aaa".to_string(), "nvt-bbb".to_string()];
        let tables = vec!["nanovm_aaa".to_string(), "nanovm_bbb".to_string()];
        let live = vec!["aaa".to_string()]; // aaa is a running VM
        let n = reap_orphans_from_lists_excluding_live(&r.clone(), &ifaces, &tables, &live);
        // Only bbb's iface + table were removed: 2.
        assert_eq!(n, 2);
        let log = r.log();
        // The live sandbox's iface and table never show up in the
        // runner call log.
        for call in &log {
            for arg in &call.argv {
                assert_ne!(arg, "nvt-aaa", "live VM iface must never be deleted");
                assert_ne!(arg, "nanovm_aaa", "live VM table must never be deleted");
            }
        }
    }

    #[test]
    fn reap_excluding_live_with_empty_live_set_is_equivalent_to_plain_reap() {
        let r = Recorder::new();
        let ifaces = vec!["nvt-xxx".to_string()];
        let tables = vec!["nanovm_xxx".to_string()];
        let n = reap_orphans_from_lists_excluding_live(&r.clone(), &ifaces, &tables, &[]);
        assert_eq!(n, 2);
    }

    #[test]
    fn new_sandbox_id_is_11_bytes_of_alphabet_and_unique() {
        let a = new_sandbox_id();
        let b = new_sandbox_id();
        assert_eq!(a.len(), 11);
        assert_eq!(b.len(), 11);
        assert_ne!(a, b);
        for c in a.chars().chain(b.chars()) {
            assert!(
                c.is_ascii_hexdigit() && !c.is_ascii_uppercase(),
                "id char `{c}` outside lowercase hex alphabet"
            );
        }
        // Must fit the IFNAMSIZ-1 TAP name cap and the table-name
        // generator regex.
        let iface = format!("nvt-{a}");
        assert!(iface.len() < 16);
        let table = crate::nftables_ruleset::SandboxTableName::new(&a);
        assert!(
            table.is_some(),
            "generated id must satisfy table-name regex"
        );
    }

    #[test]
    fn new_sandbox_id_many_ids_have_no_near_term_collisions() {
        // Birthday-style probe: 2000 consecutive ids. With 44 bits
        // the expected collision count is ~4.5e-8, so any collision
        // here points at a bug in the generator (e.g. counter-only
        // fallback after an urandom regression).
        let mut seen = std::collections::HashSet::new();
        for _ in 0..2000 {
            let id = new_sandbox_id();
            assert!(seen.insert(id.clone()), "duplicate id `{id}` within 2000");
        }
    }

    #[test]
    fn create_applies_tc_tbf_when_bandwidth_cap_set() {
        let r = Recorder::new();
        let policy = GuestNetworkPolicy {
            bandwidth_bytes_per_sec: Some(10_000_000),
            ..Default::default()
        };
        let _sb = NetworkSandbox::create(&policy, "abc123", Box::new(r.clone())).unwrap();
        let log = r.log();
        // Order: nft, tuntap, link set up, tc qdisc add. 4 commands.
        assert_eq!(log.len(), 4);
        assert_eq!(log[3].program, "tc");
        assert_eq!(
            log[3].argv[0..5],
            ["qdisc", "add", "dev", "nvt-abc123", "root"]
        );
        assert!(log[3].argv.iter().any(|a| a == "tbf"));
        // 10_000_000 B/s × 8 = 80_000_000 bit/s.
        assert!(log[3].argv.iter().any(|a| a == "80000000bit"));
    }

    #[test]
    fn create_skips_tc_when_no_bandwidth_cap() {
        let r = Recorder::new();
        let _sb = NetworkSandbox::create(
            &GuestNetworkPolicy::default(),
            "abc123",
            Box::new(r.clone()),
        )
        .unwrap();
        let log = r.log();
        assert_eq!(log.len(), 3, "no tc step without bandwidth_bytes_per_sec");
        assert!(log.iter().all(|c| c.program != "tc"));
    }

    #[test]
    fn create_rolls_back_everything_when_tc_fails() {
        let r = Recorder::new();
        r.fail_when_arg_is("qdisc");
        let policy = GuestNetworkPolicy {
            bandwidth_bytes_per_sec: Some(1_000_000),
            ..Default::default()
        };
        let err = NetworkSandbox::create(&policy, "abc123", Box::new(r.clone()))
            .expect_err("tc failure must bubble");
        assert!(matches!(err, NetSetupError::CommandFailed { .. }));
        let log = r.log();
        // 4 create steps (nft, tuntap, link set up, tc) + 3 rollback
        // (link set down, link del, nft destroy) = 7.
        assert_eq!(log.len(), 7);
        assert_eq!(log[3].program, "tc");
        assert_eq!(log[4].argv[0..2], ["link", "set"]);
        assert_eq!(log[5].argv[0..2], ["link", "del"]);
        assert_eq!(log[6].program, "nft");
        assert!(log[6].stdin.as_deref().unwrap().contains("destroy table"));
    }

    #[test]
    fn invalid_sandbox_id_is_rejected_before_any_command() {
        let r = Recorder::new();
        let err = NetworkSandbox::create(
            &GuestNetworkPolicy::default(),
            "bad;id",
            Box::new(r.clone()),
        )
        .expect_err("sandbox id must be rejected");
        assert!(matches!(err, NetSetupError::InvalidSandboxId(_)));
        assert!(r.log().is_empty());
    }

    #[test]
    fn invalid_iface_is_rejected_before_any_command() {
        let r = Recorder::new();
        let long_id = "a".repeat(32);
        let err = NetworkSandbox::create(
            &GuestNetworkPolicy::default(),
            &long_id,
            Box::new(r.clone()),
        )
        .expect_err("iface too long must be rejected");
        assert!(matches!(
            err,
            NetSetupError::Ruleset(RulesetError::InvalidInterfaceName(_))
        ));
        assert!(r.log().is_empty());
    }
}
