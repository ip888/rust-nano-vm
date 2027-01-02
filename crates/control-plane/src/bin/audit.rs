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
    /// Require a previously retained positive sequence during check.
    #[arg(long, requires = "trusted_digest")]
    trusted_seq: Option<u64>,
    /// Require the digest recorded at that sequence (64 lowercase hex digits).
    #[arg(long, requires = "trusted_seq")]
    trusted_digest: Option<String>,
}

fn main() -> io::Result<()> {
    let options = Options::parse();
    let rotate = matches!(options.operation, Operation::Rotate);
    let (seq, digest) = match (options.trusted_seq, options.trusted_digest) {
        (None, None) => AuditLog::check_chain(&options.directory, rotate)?,
        (Some(seq), Some(digest)) if !rotate => {
            AuditLog::check_chain_from_tip(&options.directory, seq, &digest)?
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "use both trusted checkpoint options with check only",
            ))
        }
    };
    println!("v1 {seq} {digest}");
    Ok(())
}
