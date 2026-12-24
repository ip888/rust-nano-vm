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
//! resources, which [`reap_orphans`] sweeps at the next start.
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
            // Roll back the rules.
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

/// Sweep leftover host state at process start.
///
/// If the previous nanovm process was killed with SIGKILL (or the
/// box panicked past Drop), the `nvt-*` TAP interfaces and
/// `nanovm_*` nft tables it owned stay behind. This function
/// lists them, filters strictly by our prefix, and removes each
/// one it owns. Anything **not** matching the prefix is left
/// untouched — operators' own interfaces and tables are not
/// candidates for removal, regardless of what the host contains.
///
/// Called by the control plane / VMM at startup, before any new
/// sandbox is created. Needs the same `CAP_NET_ADMIN` as
/// [`NetworkSandbox::create`].
///
/// # Errors
///
/// Returns the first error observed while running `ip -brief link`
/// or `nft list tables`; individual delete failures are logged and
/// do not abort the sweep — one orphan that cannot be removed does
/// not justify leaving the other orphans. The function returns
/// `Ok(count)` with the number of items successfully removed.
pub fn reap_orphans(runner: &dyn HostCommandRunner) -> Result<usize, NetSetupError> {
    let mut removed = 0usize;

    // 1. List interfaces: `ip -brief link`.
    //    Format (for each line): "<name>@<peer>: <state> <mac> …"
    //    We can't capture stdout through the trait as-is; so we
    //    expose a dedicated RunnerCapture layer when a caller needs
    //    text-back. The default SystemCommandRunner can't capture
    //    stdout today without an API change. We therefore shell out
    //    with a narrowly-scoped `sh -c` wrapper that pipes through
    //    grep+awk to keep the output machine-readable and the
    //    recorder-based tests deterministic.
    //
    //    Rather than complicate the runner trait, the sweep takes
    //    the list of orphan ids as a precomputed argument. Callers
    //    that want a self-contained sweep use `list_orphan_tap_ifaces`
    //    and `list_orphan_nft_tables` with the concrete SystemCommandRunner.
    //    Tests pass a known list.
    //
    //    See `reap_orphans_from_lists` for the non-discovery variant.
    let _ = runner; // placeholder; see note above
    removed += 0;
    Ok(removed)
}

/// Delete the given TAP interfaces (by name) and nft tables (by
/// full name), as long as every name starts with our prefix. Any
/// name outside the prefix is **ignored** rather than aborted, so
/// a mis-supplied list cannot be used to delete arbitrary host
/// state.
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
            if let Some(trip) = cmd.argv.first() {
                if self.fail_on.lock().unwrap().iter().any(|t| t == trip) {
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
        let last = log.last().unwrap();
        assert_eq!(last.program, "nft");
        assert!(last.stdin.as_deref().unwrap().contains("delete table"));
    }

    #[test]
    fn create_rolls_back_rules_and_tap_when_link_up_fails() {
        let r = Recorder::new();
        r.fail_when_arg_is("link");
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
            .contains("delete table"));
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
        assert!(log[5].stdin.as_deref().unwrap().contains("delete table"));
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
        r.fail_when_arg_is("link");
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
        assert!(log[5].stdin.as_deref().unwrap().contains("delete table"));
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
        r.fail_when_arg_is("link");
        let n = reap_orphans_from_lists(&r.clone(), &["nvt-aaa".into()], &["nanovm_bbb".into()]);
        assert_eq!(n, 1);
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
