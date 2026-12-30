//! Command-line front end for the portable lifecycle simulation.
#![forbid(unsafe_code)]

mod simulation;

use serde_json::{json, Value};
use simulation::Simulation;
use std::io::{self, BufRead, Read, Write};
use std::process::ExitCode;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const STEPS: &str = "prepare, snapshot, scale [--workers 1|2|4], status, stop";
const HELP: &str = "NanoVM portable simulation — no KVM, isolation or guest code.
  nanovm-demo run [--workers 1|2|4]   Run a sample from start to cleanup
  nanovm-demo session                 Type one command per line
  nanovm-demo doctor                  Show platform and backend
  nanovm-demo plan [--workers 1|2|4]  Print input for a Linux local session
Only simulated lifecycle state and a counter are copied. No VM performance data.";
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
        ["--workers", n @ ("1" | "2" | "4")] => Ok(n.parse()?),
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
    // Ignore argv[0] and reject malformed input without a Unicode panic.
    let args = std::env::args_os()
        .skip(1)
        .map(|arg| arg.into_string().map_err(|_| "expected UTF-8 commands"))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let mut out = io::stdout().lock();
    match args.as_slice() {
        ["--version"] => println!("nanovm-demo {VERSION}"),
        ["--help"] | ["-h"] => println!("{HELP}"),
        ["doctor"] => emit(
            &mut out,
            json!({"event":"doctor","os":std::env::consts::OS,
            "arch":std::env::consts::ARCH,"version":VERSION,"uses_kvm":false,"isolation":false}),
        )?,
        ["plan", rest @ ..] => print!("{}", plan(workers(rest)?)),
        [] | ["run", ..] | ["session"] => {
            eprintln!(
                "SIMULATION • No KVM or isolation. Sequential in-memory copies, no guest code."
            );
            let mut backend = Simulation::default();
            if args == ["session"] {
                eprintln!("{STEPS}. Type cancel to abort. EOF cleans up.");
                session(&mut backend, io::stdin().lock(), out)?;
            } else {
                let commands = plan(workers(args.get(1..).unwrap_or_default())?);
                session(&mut backend, commands.as_bytes(), out)?;
            }
        }
        _ => return Err(HELP.into()),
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
