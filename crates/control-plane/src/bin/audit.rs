//! Verify all v1 segments or start a new segment with the writer stopped.
use clap::{Parser, ValueEnum};
use control_plane::AuditLog;
use std::{io, path::PathBuf};

#[derive(Clone, ValueEnum)]
enum Operation {
    Check,
    Rotate,
}

/// Verify a private v1 audit directory with the writer stopped.
#[derive(Parser)]
#[command(name = "nanovm-audit", bin_name = "nanovm-audit")]
struct Options {
    operation: Operation,
    directory: PathBuf,
}

fn main() -> io::Result<()> {
    let options = Options::parse();
    let rotate = matches!(options.operation, Operation::Rotate);
    let (seq, digest) = AuditLog::check_chain(&options.directory, rotate)?;
    println!("v1 {seq} {digest}");
    Ok(())
}
