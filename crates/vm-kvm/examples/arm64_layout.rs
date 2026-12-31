//! Produce the fixture's DTS or check its compiled size. Never opens KVM.
use std::{fs, io, io::Write};
use vm_kvm::aarch64::BootPlan;

fn main() -> io::Result<()> {
    let image = fs::read("Image")?;
    let bytes = fs::metadata("initramfs.cpio")?.len();
    let plan = BootPlan::new(&image, bytes).map_err(io::Error::other)?;
    fs::write("board.dts", plan.tree_source())?;
    if fs::exists("board.dtb")? {
        let tree = plan
            .tree_range(&fs::read("board.dtb")?)
            .map_err(io::Error::other)?;
        writeln!(
            io::stdout(),
            "PC={:#x} x0={:#x} x1=x2=x3=0 initrd={:#x?} dtb={:#x?}",
            plan.image().start,
            plan.registers()[0],
            plan.initrd(),
            tree
        )?;
    }
    Ok(())
}
