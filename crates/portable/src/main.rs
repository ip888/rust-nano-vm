//! Command-line front end for the portable lifecycle simulation.
#![forbid(unsafe_code)]

mod simulation;

use clap::{Parser, Subcommand};
use serde_json::{json, Value};
use simulation::Simulation;
use std::io::{self, BufRead, Read, Write};
use std::process::ExitCode;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const STEPS: &str = "prepare, snapshot, scale [--workers 1|2|4], status, stop";
#[derive(Parser)]
#[command(
    name = "nanovm-demo",
    bin_name = "nanovm-demo",
    version,
    about = "Offline lifecycle simulation. No KVM, guest code, isolation or performance data."
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Action>,
}

#[derive(Subcommand)]
enum Action {
    /// Run the sample from start to cleanup (default).
    Run(Batch),
    /// Type one lifecycle command per line.
    Session,
    /// Show platform, version and backend.
    Doctor,
    /// Print input for a Linux local session without executing it.
    Plan(Batch),
}

#[derive(clap::Args)]
struct Batch {
    /// Number of sequential simulated copies or planned Linux workers.
    #[arg(long,default_value="1",value_parser=parse_count)]
    workers: u8,
}

fn parse_count(s: &str) -> std::result::Result<u8, String> {
    match s {
        "1" => Ok(1),
        "2" => Ok(2),
        "4" => Ok(4),
        _ => Err("choose --workers 1, 2 or 4".into()),
    }
}

const MAX_LINE: u64 = 128;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

trait ExecutionBackend {
    fn prepare(&mut self) -> Result<Value>;
    fn snapshot(&mut self) -> Result<Value>;
    fn scale(&mut self, workers: u8) -> Result<Value>;
    fn status(&self) -> Value;
    fn stop(&mut self) -> Result<Value>;
}

fn workers(args: &[&str]) -> Result<u8> {
    match args {
        [] => Ok(1),
        ["--workers", n] => Ok(parse_count(n)?),
        _ => Err("choose --workers 1, 2 or 4".into()),
    }
}

fn plan(count: u8) -> String {
    format!("prepare\nsnapshot\nscale --workers {count}\nstatus\nstop\n")
}

fn emit(out: &mut impl Write, mut value: Value) -> Result<()> {
    value["backend"] = json!("simulation");
    writeln!(out, "{value}")?;
    out.flush()?;
    Ok(())
}

fn session(
    backend: &mut impl ExecutionBackend,
    mut input: impl BufRead,
    mut out: impl Write,
) -> Result<()> {
    let work = (|| -> Result<()> {
        loop {
            let mut line = String::new();
            let size = input.by_ref().take(MAX_LINE + 1).read_line(&mut line)?;
            if size == 0 {
                break;
            }
            if size as u64 > MAX_LINE {
                return Err("command too long".into());
            }
            let args: Vec<_> = line.split_whitespace().collect();
            let event = match args.as_slice() {
                [] => continue,
                ["prepare"] => backend.prepare()?,
                ["snapshot"] => backend.snapshot()?,
                ["scale", rest @ ..] => backend.scale(workers(rest)?)?,
                ["status"] => backend.status(),
                ["stop"] => break,
                ["cancel"] => return Err("session cancelled".into()),
                _ => return Err(format!("expected {STEPS} or cancel").into()),
            };
            emit(&mut out, event)?;
        }
        Ok(())
    })();
    let stopped = backend.stop()?;
    emit(&mut out, stopped)?;
    work
}

fn run() -> Result<()> {
    let mut out = io::stdout().lock();
    let action = Cli::parse()
        .command
        .unwrap_or(Action::Run(Batch { workers: 1 }));
    match action {
        Action::Doctor => emit(
            &mut out,
            json!({"event":"doctor","os":std::env::consts::OS,
            "arch":std::env::consts::ARCH,"version":VERSION,"uses_kvm":false,"isolation":false}),
        )?,
        Action::Plan(batch) => print!("{}", plan(batch.workers)),
        Action::Run(_) | Action::Session => {
            eprintln!(
                "SIMULATION • No KVM or isolation. Sequential in-memory copies, no guest code."
            );
            let mut backend = Simulation::default();
            if let Action::Run(batch) = action {
                let commands = plan(batch.workers);
                session(&mut backend, commands.as_bytes(), out)?;
            } else {
                eprintln!("{STEPS}. Type cancel to abort. EOF cleans up.");
                session(&mut backend, io::stdin().lock(), out)?;
            }
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("nanovm-demo: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trial(script: &str, ok: bool) -> Vec<Value> {
        let mut out = Vec::new();
        let mut sim = Simulation::default();
        assert_eq!(session(&mut sim, script.as_bytes(), &mut out).is_ok(), ok);
        let rows: Vec<Value> = out
            .split(|b| *b == b'\n')
            .filter(|b| !b.is_empty())
            .map(|b| serde_json::from_slice(b).unwrap())
            .collect();
        assert!(rows.iter().all(|r| r["backend"] == "simulation"));
        assert_eq!(rows.last().unwrap()["cleaned"], true);
        assert_eq!(sim.status()["guests"], 0);
        assert_eq!(sim.status()["snapshots"], 0);
        rows
    }

    #[test]
    fn arguments_are_bounded() {
        assert!(Cli::try_parse_from(["demo", "plan", "--workers", "10"]).is_err());
        assert!(Cli::try_parse_from(["demo", "run", "--workers", "2"]).is_ok());
        assert!(Cli::try_parse_from(["demo", "session", "sh"]).is_err());
    }

    #[test]
    fn reusable() {
        let rows = trial(
            "prepare\nsnapshot\nscale\nscale --workers 2\nstatus\nstop\n",
            true,
        );
        assert_eq!(rows[4]["forks"], 3);
        assert_eq!(rows[4]["snapshots"], 1);
        assert_ne!(
            rows[2]["results"][0]["fork_id"],
            rows[3]["results"][1]["fork_id"]
        );
        assert_eq!(rows[3]["results"][1]["counter"], 1);
        trial(&plan(4), true);
    }

    #[test]
    fn stop_on_error_cancel_and_eof() {
        for bad in [
            "snapshot",
            "scale",
            "prepare\nprepare",
            "prepare\nsnapshot\nsnapshot",
            "prepare\nsnapshot\nscale --workers 10",
            "prepare\ncancel",
            "unknown",
            &"A".repeat(129),
        ] {
            trial(bad, false);
        }
        trial("prepare\nsnapshot\n", true);
    }
}
