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
//! 1. `ip tuntap add dev <iface> mode tap` succeeded;
//! 2. `ip link set <iface> up` succeeded;
//! 3. `nft -f -` with the generated ruleset succeeded;
//! 4. steps 1–3 had no partial failure that left state on the host.
//!
//! If any step fails, the module runs the tear-down of whatever
//! state previous steps installed, so the caller sees a clean
//! "nothing was changed" error. This is the "must not start with
//! networking if rules failed to load" rule from the design.
//!
//! On `Drop`, the sandbox runs teardown unconditionally:
//! `nft delete table …` then `ip link del <iface>`. A failure in
//! Drop is logged (there is no return channel) and leaves at most
//! orphan resources; a periodic sweep can reap them.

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
        runner.run(&step_tap)?;

        let step_up = Command {
            program: "ip".into(),
            argv: vec!["link".into(), "set".into(), iface.clone(), "up".into()],
            stdin: None,
        };
        if let Err(e) = runner.run(&step_up) {
            let _ = runner.run(&Command {
                program: "ip".into(),
                argv: vec!["link".into(), "del".into(), iface.clone()],
                stdin: None,
            });
            return Err(e);
        }

        let step_nft = Command {
            program: "nft".into(),
            argv: vec!["-f".into(), "-".into()],
            stdin: Some(ruleset),
        };
        if let Err(e) = runner.run(&step_nft) {
            let _ = runner.run(&Command {
                program: "ip".into(),
                argv: vec!["link".into(), "del".into(), iface.clone()],
                stdin: None,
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
    /// are a no-op.
    pub fn teardown(&mut self) -> Result<(), NetSetupError> {
        if self.torn_down {
            return Ok(());
        }
        self.torn_down = true;
        let nft = Command {
            program: "nft".into(),
            argv: vec!["-f".into(), "-".into()],
            stdin: Some(destroy_ruleset(&self.table)),
        };
        let ip = Command {
            program: "ip".into(),
            argv: vec!["link".into(), "del".into(), self.iface.clone()],
            stdin: None,
        };
        let r1 = self.runner.run(&nft);
        let r2 = self.runner.run(&ip);
        r1.and(r2)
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
    fn create_runs_tap_up_nft_in_order() {
        let r = Recorder::new();
        let _sb = NetworkSandbox::create(
            &GuestNetworkPolicy::default(),
            "abc123",
            Box::new(r.clone()),
        )
        .unwrap();
        let log = r.log();
        assert!(log.len() >= 3);
        assert_eq!(log[0].program, "ip");
        assert_eq!(log[0].argv[0..3], ["tuntap", "add", "dev"]);
        assert_eq!(log[1].program, "ip");
        assert_eq!(log[1].argv, vec!["link", "set", "nvt-abc123", "up"]);
        assert_eq!(log[2].program, "nft");
        assert_eq!(log[2].argv, vec!["-f", "-"]);
        assert!(log[2].stdin.as_deref().unwrap().contains("add table"));
    }

    #[test]
    fn create_rolls_back_on_link_up_failure() {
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
        let last = log.last().unwrap();
        assert_eq!(last.program, "ip");
        assert_eq!(last.argv[0..2], ["link", "del"]);
    }

    #[test]
    fn create_rolls_back_on_nft_failure() {
        let r = Recorder::new();
        r.fail_when_arg_is("-f");
        let err = NetworkSandbox::create(
            &GuestNetworkPolicy::default(),
            "abc123",
            Box::new(r.clone()),
        )
        .expect_err("nft failure must bubble and roll back");
        assert!(matches!(err, NetSetupError::CommandFailed { .. }));
        let log = r.log();
        let last = log.last().unwrap();
        assert_eq!(last.program, "ip");
        assert_eq!(last.argv[0..2], ["link", "del"]);
    }

    #[test]
    fn teardown_runs_nft_delete_then_ip_link_del() {
        let r = Recorder::new();
        let mut sb = NetworkSandbox::create(
            &GuestNetworkPolicy::default(),
            "abc123",
            Box::new(r.clone()),
        )
        .unwrap();
        sb.teardown().unwrap();
        let log = r.log();
        assert_eq!(log.len(), 5);
        assert_eq!(log[3].program, "nft");
        assert!(log[3].stdin.as_deref().unwrap().contains("delete table"));
        assert_eq!(log[4].program, "ip");
        assert_eq!(log[4].argv, vec!["link", "del", "nvt-abc123"]);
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
        assert_eq!(log.len(), 5);
        assert!(log[3].stdin.as_deref().unwrap().contains("delete table"));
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
