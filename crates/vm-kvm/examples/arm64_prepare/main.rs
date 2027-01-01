//! Validate pinned A2 inputs. Only --initialize accesses native ARM KVM.
//! The optional offline mapping never registers RAM or runs a guest.
use clap::Parser;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};
use vm_kvm::aarch64::BootPlan;

#[cfg(all(target_os = "linux", target_arch = "aarch64", target_endian = "little"))]
mod native;

#[derive(Parser)]
struct Args {
    /// Private directory built with tools/arm64/verify.sh.
    board: PathBuf,
    /// Load and read back a private RAM image without accessing KVM.
    #[arg(long, conflicts_with = "initialize")]
    stage: bool,
    /// After successful A1, program temporary CPU and VGIC state.
    #[arg(long)]
    initialize: bool,
}

fn pinned(dir: &Path, file: &str, limit: u64) -> Result<Vec<u8>, String> {
    let path = dir.join(file);
    let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > limit {
        return Err(format!("invalid fixture {file}"));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(limit + 1).read_to_end(&mut bytes))
        .map_err(|e| e.to_string())?;
    let row = format!("{:x}  {file}", Sha256::digest(&bytes));
    if !include_str!("../../../../tools/arm64/SHA256SUMS")
        .lines()
        .any(|s| s == row)
    {
        return Err(format!("digest mismatch for {file}"));
    }
    println!("{row}");
    Ok(bytes)
}

#[derive(Debug, PartialEq, Copy, Clone)]
enum Step {
    Cpu0Psci02,
    GicV3,
    Distributor(u64),
    Redistributor(u64),
    Irqs(u32),
    VirtualTimer(i32),
    PhysicalTimer(i32),
    InitGic,
    Entry { pc: u64, pstate: u64, x: [u64; 4] },
}
fn setup(plan: &BootPlan, mut apply: impl FnMut(Step) -> Result<(), String>) -> Result<(), String> {
    use Step::*;
    for step in [
        Cpu0Psci02,
        GicV3,
        Distributor(0x0800_0000),
        Redistributor(0x080a_0000),
        Irqs(64),
        VirtualTimer(27),
        PhysicalTimer(30),
        InitGic,
        Entry {
            pc: plan.image().start,
            pstate: 0x3c5,
            x: plan.registers(),
        },
    ] {
        apply(step).map_err(|e| format!("{step:?} failed: {e}"))?;
    }
    Ok(())
}

fn main() -> Result<(), String> {
    let args = Args::parse();
    let image = pinned(&args.board, "Image", 192 << 20)?;
    let initrd = pinned(&args.board, "initramfs.cpio", 62 << 20)?;
    let plan = BootPlan::new(&image, initrd.len() as u64)?;
    let dtb = pinned(&args.board, "board.dtb", 2 << 20)?;
    let tree = plan.tree_range(&dtb)?;
    println!(
        "Image {:?}, initrd {:?}, DTB {tree:?}",
        plan.image(),
        plan.initrd()
    );
    if args.stage {
        use vm_memory::{Bytes, GuestAddress};
        let ram = plan.stage(&image, &initrd, &dtb)?;
        let mut buf = [0; 16384];
        for (mut addr, data) in [
            (plan.image().start, image),
            (plan.initrd().start, initrd),
            (tree.start, dtb),
        ] {
            for chunk in data.chunks(buf.len()) {
                let readback = &mut buf[..chunk.len()];
                ram.read_slice(readback, GuestAddress(addr))
                    .map_err(|e| e.to_string())?;
                if readback != chunk {
                    return Err(format!("RAM mismatch at {addr:#x}"));
                }
                addr += chunk.len() as u64;
            }
        }
        println!("Offline RAM readback passed. No guest ran.");
        return Ok(());
    }
    if args.initialize {
        #[cfg(all(target_os = "linux", target_arch = "aarch64", target_endian = "little"))]
        {
            native::initialize(&plan)?;
            println!("Temporary CPU and GIC released. No guest ran.");
            return Ok(());
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
        return Err("requires little-endian Linux ARM64 KVM".into());
    }
    setup(&plan, |s| {
        println!("plan {s:?}");
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::{Step::*, *};
    #[test]
    fn ordered_and_fail_closed() {
        let mut image = [0u8; 64];
        image[56..60].copy_from_slice(b"ARM\x64");
        image[18] = 1;
        image[10] = 8;
        image[24] = 2;
        let plan = BootPlan::new(&image, 1024).unwrap();
        let mut steps = vec![];
        setup(&plan, |s| {
            steps.push(s);
            Ok(())
        })
        .unwrap();
        assert_eq!(
            steps,
            [
                Cpu0Psci02,
                GicV3,
                Distributor(0x0800_0000),
                Redistributor(0x080a_0000),
                Irqs(64),
                VirtualTimer(16 + 11),
                PhysicalTimer(16 + 14),
                InitGic,
                Entry {
                    pc: 0x4008_0000,
                    pstate: 0x3c5,
                    x: [0x4fe0_0000, 0, 0, 0]
                }
            ]
        );
        for (index, fail) in steps.iter().enumerate() {
            let mut seen = vec![];
            assert!(setup(&plan, |step| {
                seen.push(step);
                if step == *fail {
                    Err("injected".into())
                } else {
                    Ok(())
                }
            })
            .is_err());
            assert_eq!(seen, steps[..=index]);
        }
    }
}
