//! Verify all v1 segments or start a new segment with the writer stopped.
use control_plane::AuditLog;
use std::{env, io, path::Path};

fn main() -> io::Result<()> {
    let mut args = env::args_os().skip(1);
    let invalid = || io::Error::other("usage: nanovm-audit check|rotate DIRECTORY");
    let rotate = match args.next().as_deref().and_then(|v| v.to_str()) {
        Some("check") => false,
        Some("rotate") => true,
        _ => return Err(invalid()),
    };
    let root = args.next().ok_or_else(invalid)?;
    if args.next().is_some() {
        return Err(invalid());
    }
    let (seq, digest) = AuditLog::check_chain(Path::new(&root), rotate)?;
    println!("v1 {seq} {digest}");
    Ok(())
}
