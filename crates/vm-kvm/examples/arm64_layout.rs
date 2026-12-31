//! Emit DTS on stdout from a private fixture directory. If present, also
//! validate the compiled tree's bounds. No file writes and no KVM access.
use std::{fs, io, io::Read};
use vm_kvm::aarch64::BootPlan;

fn size(name: &str, limit: u64) -> io::Result<u64> {
    let meta = fs::symlink_metadata(name)?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > limit {
        return Err(io::Error::other(format!(
            "bad fixture type or size for {name}"
        )));
    }
    Ok(meta.len())
}

fn read(name: &str, limit: u64) -> io::Result<Vec<u8>> {
    let len = size(name, limit)?;
    let mut data = Vec::new();
    fs::File::open(name)?.take(len + 1).read_to_end(&mut data)?;
    if data.len() as u64 != len {
        return Err(io::Error::other("fixture changed during read"));
    }
    Ok(data)
}

fn main() -> io::Result<()> {
    let image = read("Image", 192 << 20)?;
    let plan =
        BootPlan::new(&image, size("initramfs.cpio", 62 << 20)?).map_err(io::Error::other)?;
    match fs::symlink_metadata("board.dtb") {
        Ok(_) => {
            let tree = plan
                .tree_range(&read("board.dtb", 2 << 20)?)
                .map_err(io::Error::other)?;
            eprintln!(
                "PC={:#x} x0={:#x} x1=x2=x3=0 initrd={:#x?} dtb={:#x?}",
                plan.image().start,
                plan.registers()[0],
                plan.initrd(),
                tree
            );
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    print!("{}", plan.tree_source());
    Ok(())
}
