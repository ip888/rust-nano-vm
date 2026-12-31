//! One vCPU, 4 KiB pages, 256 MiB RAM. Keep this model separate from x86
//! port I/O, boot_params, PIT and CPUID. No guest allocation or KVM ioctl.
use std::ops::Range;

const MIB: u64 = 1 << 20;
const RAM: Range<u64> = 0x4000_0000..0x5000_0000;
const DTB: u64 = RAM.end - 2 * MIB;
const INITRD: u64 = RAM.start + 192 * MIB;

/// Linux entry state for this board. The future backend must set PC and x0
/// through x3 before entering the kernel with interrupts masked and MMU off.
#[derive(Debug, PartialEq, Eq)]
pub struct BootPlan {
    image: Range<u64>,
    initrd: Range<u64>,
}

impl BootPlan {
    /// Inspect the 64-byte header of an uncompressed modern Linux Image.
    /// Reserve both its file bytes and the full effective in-memory extent.
    pub fn new(image: &[u8], initrd_bytes: u64) -> Result<Self, &'static str> {
        let header = image.get(..64).ok_or("short ARM64 Image header")?;
        if &header[56..60] != b"ARM\x64" {
            return Err("expected uncompressed Linux ARM64 Image");
        }
        let word = |at| u64::from_le_bytes(header[at..at + 8].try_into().unwrap());
        let (offset, size, flags) = (word(8), word(16), word(24));
        // Bit 0 is endian, bits 1-2 encode page size, bit 3 permits flexible placement.
        if flags & !8 != 2 || size == 0 || !offset.is_multiple_of(4096) {
            return Err("expected modern little-endian 4 KiB ARM64 kernel");
        }
        let start = RAM
            .start
            .checked_add(offset)
            .ok_or("Image offset overflow")?;
        let end = start
            .checked_add(size.max(image.len() as u64))
            .ok_or("Image size overflow")?;
        if end > INITRD {
            return Err("Image exceeds its reserved range");
        }
        let stop = INITRD
            .checked_add(initrd_bytes)
            .ok_or("initramfs size overflow")?;
        if initrd_bytes == 0 || stop > DTB {
            return Err("empty initramfs or overlap with device tree");
        }
        Ok(Self {
            image: start..end,
            initrd: INITRD..stop,
        })
    }

    /// Reserved guest physical addresses for kernel, including BSS.
    pub fn image(&self) -> Range<u64> {
        self.image.clone()
    }

    /// Exact guest physical addresses for initramfs bytes.
    pub fn initrd(&self) -> Range<u64> {
        self.initrd.clone()
    }

    /// Linux boot register values, in order x0, x1, x2, x3.
    pub fn registers(&self) -> [u64; 4] {
        [DTB, 0, 0, 0]
    }

    /// Return the guest range for the compiled board tree. Full property
    /// validation belongs to the fixture checks before any hardware test.
    pub fn tree_range(&self, dtb: &[u8]) -> Result<Range<u64>, &'static str> {
        if !(40..=2 * MIB as usize).contains(&dtb.len())
            || dtb[..4] != 0xd00d_feed_u32.to_be_bytes()
            || dtb[4..8] != (dtb.len() as u32).to_be_bytes()
        {
            return Err("invalid FDT header, length or reservation");
        }
        Ok(DTB..DTB + dtb.len() as u64)
    }

    /// Render only validated numeric initrd bounds. No external DTS input.
    pub fn tree_source(&self) -> String {
        include_str!("arm64.dts.in")
            .replace("INITRD_START", &format!("{:#x}", self.initrd.start))
            .replace("INITRD_END", &format!("{:#x}", self.initrd.end))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kernel(offset: u64, size: u64, flags: u64) -> [u8; 64] {
        let mut h = [0; 64];
        h[8..16].copy_from_slice(&offset.to_le_bytes());
        h[16..24].copy_from_slice(&size.to_le_bytes());
        h[24..32].copy_from_slice(&flags.to_le_bytes());
        h[56..60].copy_from_slice(b"ARM\x64");
        h
    }

    #[test]
    fn one_aligned_window_and_no_overlap() {
        let plan = BootPlan::new(&kernel(0x80000, 32 * MIB, 10), 3 * MIB).unwrap();
        assert_eq!(plan.image().start, 0x4008_0000);
        assert_eq!(plan.initrd(), INITRD..INITRD + 3 * MIB);
        assert_eq!(plan.registers(), [0x4fe0_0000, 0, 0, 0]);
        assert!(RAM.start.is_multiple_of(1 << 30) && RAM.end - RAM.start <= 32 << 30);
        assert_eq!(DTB % (2 * MIB), 0);
        assert!(plan
            .tree_source()
            .contains("linux,initrd-end = <0 0x4c300000>"));
    }

    #[test]
    fn malformed_kernel_or_overflow() {
        for n in 0..=64 {
            assert!(BootPlan::new(&vec![0; n], 1).is_err());
        }
        for (off, size, flags) in [
            (0, 0, 2),
            (0, 64, 3),
            (0, 64, 4),
            (0, 64, 6),
            (0, 64, 18),
            (1, 64, 2),
            (u64::MAX - 4095, 64, 2),
            (0, u64::MAX, 2),
            (0, 192 * MIB + 1, 2),
        ] {
            assert!(BootPlan::new(&kernel(off, size, flags), 1).is_err());
        }
        let mut padded = kernel(192 * MIB - 4096, 4096, 2).to_vec();
        padded.resize(4097, 0);
        assert!(BootPlan::new(&padded, 1).is_err());
    }

    #[test]
    fn validate_initramfs_and_tree_boundaries() {
        let h = kernel(0, 192 * MIB, 2);
        for n in [0, DTB - INITRD + 1, u64::MAX] {
            assert!(BootPlan::new(&h, n).is_err());
        }
        let plan = BootPlan::new(&h, DTB - INITRD).unwrap();
        for n in [0, 39, 40, 2 * 1024 * 1024 + 1] {
            assert!(plan.tree_range(&vec![0; n]).is_err());
        }
        let mut dtb = [0; 40];
        dtb[..4].copy_from_slice(&0xd00d_feed_u32.to_be_bytes());
        assert!(plan.tree_range(&dtb).is_err());
        dtb[4..8].copy_from_slice(&40_u32.to_be_bytes());
        assert_eq!(plan.tree_range(&dtb).unwrap(), DTB..DTB + 40);
    }
}
