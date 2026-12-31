//! x86-64 Linux boot and machine model. No ARM guest uses these register
//! layouts, I/O ports, interrupt wiring, CPUID or timer state.
use super::*;
pub(super) mod vmstate;
use kvm_bindings::{
    kvm_fpu, kvm_pit_config, kvm_regs, kvm_segment, kvm_sregs, KVM_MAX_CPUID_ENTRIES,
    KVM_PIT_SPEAKER_DUMMY,
};
use linux_loader::cmdline::Cmdline;
use linux_loader::configurator::linux::LinuxBootConfigurator;
use linux_loader::configurator::{BootConfigurator, BootParams};
use linux_loader::loader::bootparam::{boot_params, setup_header};
use linux_loader::loader::{load_cmdline, BzImage, KernelLoader};

pub(super) fn configure_machine(vm_fd: &VmFd) -> VmResult<()> {
    vm_fd
        .set_tss_address(
            usize::try_from(KVM_TSS_ADDRESS)
                .map_err(|_| VmError::Backend("vm-kvm: TSS address overflow".into()))?,
        )
        .map_err(|e| VmError::Backend(format!("set TSS address: {e}")))?;
    let pit_config = kvm_pit_config {
        flags: KVM_PIT_SPEAKER_DUMMY,
        ..Default::default()
    };
    vm_fd
        .create_irq_chip()
        .map_err(|e| VmError::Backend(format!("create irqchip: {e}")))?;
    vm_fd
        .create_pit2(pit_config)
        .map_err(|e| VmError::Backend(format!("create PIT: {e}")))?;

    Ok(())
}

pub(super) fn restore_cpu(kvm: &Kvm, vm_fd: &VmFd, dir: &Path) -> VmResult<VcpuFd> {
    // Machine devices first (irqchip/PIT/clock), then the vCPU.
    vmstate::MachineState::read_from_dir(dir)?.restore(vm_fd)?;
    let vcpu = vm_fd
        .create_vcpu(0)
        .map_err(|e| VmError::Backend(format!("create vCPU: {e}")))?;
    let cpuid = kvm
        .get_supported_cpuid(KVM_MAX_CPUID_ENTRIES)
        .map_err(|e| VmError::Backend(format!("get supported CPUID: {e}")))?;
    vcpu.set_cpuid2(&cpuid)
        .map_err(|e| VmError::Backend(format!("set CPUID: {e}")))?;
    vmstate::VcpuState::read_from_dir(dir)?.restore(&vcpu)?;

    Ok(vcpu)
}

pub(super) fn load_linux(
    boot_plan: &KvmBootPlan,
    kernel: &Path,
    cfg: &VmConfig,
) -> VmResult<GuestAddress> {
    let mut kernel_file = File::open(kernel)
        .map_err(|e| VmError::Backend(format!("open kernel {}: {e}", kernel.display())))?;
    let kernel_load = BzImage::load(
        &boot_plan.guest_mem,
        Some(boot_plan.kernel_load_addr),
        &mut kernel_file,
        Some(GuestAddress(HIMEM_START)),
    )
    .map_err(|e| VmError::Backend(format!("load bzImage {}: {e}", kernel.display())))?;
    // linux-loader returns the load base in `kernel_load`; the
    // 64-bit entry (`startup_64`) is BZIMAGE_64BIT_ENTRY_OFFSET
    // past it. We enter the vCPU already in long mode, so jumping
    // to the load base (offset 0 = the 32-bit `startup_32`) would
    // decode 32-bit boot code as 64-bit instructions and triple-
    // fault. Add the offset to land on `startup_64`.
    let entry_point = GuestAddress(
        kernel_load
            .kernel_load
            .raw_value()
            .checked_add(BZIMAGE_64BIT_ENTRY_OFFSET)
            .ok_or_else(|| VmError::Backend("vm-kvm: entry point overflow".into()))?,
    );
    // Diagnostic: surface where linux-loader placed the kernel and
    // the computed 64-bit entry. Shown under `cargo test
    // --nocapture`; cheap and only on the kernel-boot path.
    eprintln!(
        "vm-kvm: bzImage loaded — load_base={:#x} entry(startup_64)={:#x} himem={:#x}",
        kernel_load.kernel_load.raw_value(),
        entry_point.raw_value(),
        HIMEM_START,
    );
    let cmdline_size = boot_plan.cmdline_size()?;
    load_cmdline(
        &boot_plan.guest_mem,
        GuestAddress(CMDLINE_START),
        &boot_plan.cmdline,
    )
    .map_err(|e| VmError::Backend(format!("load kernel cmdline: {e}")))?;
    // Optional initramfs: load high in guest RAM and tell the
    // kernel about it via the boot params' ramdisk fields.
    let initrd = match cfg.initrd.as_ref() {
        Some(path) => Some(load_initrd(
            &boot_plan.guest_mem,
            path,
            kernel_load.kernel_end,
        )?),
        None => None,
    };
    if let Some((addr, size)) = initrd {
        eprintln!(
            "vm-kvm: initramfs loaded — addr={:#x} size={size}",
            addr.raw_value(),
        );
    }
    configure_linux_boot(
        &boot_plan.guest_mem,
        kernel_load.setup_header,
        GuestAddress(CMDLINE_START),
        cmdline_size,
        initrd,
    )?;

    Ok(entry_point)
}

/// Minimal KVM boot resources that can be prepared without creating a VM.
#[derive(Debug)]
#[allow(dead_code)]
pub(crate) struct KvmBootPlan {
    pub(super) guest_mem: GuestMemoryMmap,
    kernel_load_addr: GuestAddress,
    initrd_load_addr: Option<GuestAddress>,
    cmdline: Cmdline,
}

#[allow(dead_code)]
impl KvmBootPlan {
    const CMDLINE_CAPACITY: usize = 4096;
    const KERNEL_LOAD_ADDR: u64 = 0x20_0000;
    const DEFAULT_CMDLINE: &str = "console=ttyS0 reboot=k panic=1 pci=off";

    pub(super) fn from_config(cfg: &VmConfig) -> VmResult<Self> {
        let mem_size = cfg
            .memory_mib
            .checked_mul(1024 * 1024)
            .ok_or_else(|| VmError::Backend("memory size overflow".into()))?;
        let mem_len = usize::try_from(mem_size)
            .map_err(|_| VmError::Backend(format!("memory size {mem_size} does not fit usize")))?;
        let guest_mem = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), mem_len)])
            .map_err(|e| VmError::Backend(format!("guest memory layout: {e}")))?;
        if guest_mem.last_addr().raw_value() < Self::KERNEL_LOAD_ADDR {
            return Err(VmError::Backend(format!(
                "vm-kvm: guest memory must extend past kernel load address {:#x}",
                Self::KERNEL_LOAD_ADDR,
            )));
        }
        let mut cmdline = Cmdline::new(Self::CMDLINE_CAPACITY)
            .map_err(|e| VmError::Backend(format!("kernel cmdline capacity: {e}")))?;
        cmdline
            .insert_str(Self::DEFAULT_CMDLINE)
            .map_err(|e| VmError::Backend(format!("default kernel cmdline: {e}")))?;
        if !cfg.cmdline.is_empty() {
            cmdline
                .insert_str(&cfg.cmdline)
                .map_err(|e| VmError::Backend(format!("kernel cmdline: {e}")))?;
        }
        // Tell the guest's virtio_mmio driver where to find our vsock
        // device. Format: <size>@<base>:<irq>. No device-tree/ACPI in
        // this minimal boot, so this cmdline param is how the guest
        // discovers an MMIO virtio device.
        if cfg.vsock_cid.is_some() {
            cmdline
                .insert_str(format!(
                    "virtio_mmio.device={VSOCK_MMIO_SIZE:#x}@{VSOCK_MMIO_BASE:#x}:{VSOCK_MMIO_IRQ}"
                ))
                .map_err(|e| VmError::Backend(format!("vsock cmdline: {e}")))?;
        }

        // virtio-net device advertisement. Unconditional for now —
        // every KVM VM gets a NIC (see KvmVmRuntime::net construction).
        // Guest's virtio_mmio driver scans cmdline tokens with this
        // prefix and registers each as a separate device; the one
        // whose DeviceID reads back as 1 (VIRTIO_ID_NET) binds to the
        // in-tree `virtio_net` driver, exposing an `eth0` interface
        // in guest userspace. The driver reads DRIVER_OK status after
        // feature negotiation; sub-PR #C commit 5 adds the queue-drain
        // + IRQ-raise paths that actually move Ethernet frames.
        {
            use virtio_net_dev::{NET_MMIO_BASE, NET_MMIO_IRQ, NET_MMIO_SIZE};
            cmdline
                .insert_str(format!(
                    "virtio_mmio.device={NET_MMIO_SIZE:#x}@{NET_MMIO_BASE:#x}:{NET_MMIO_IRQ}"
                ))
                .map_err(|e| VmError::Backend(format!("virtio-net cmdline: {e}")))?;
        }

        // ------- vsock sidecar vars continue below -------
        if cfg.vsock_cid.is_some() {
            // The Linux init path hands unknown `key=value` cmdline
            // tokens to PID 1 as environment variables. The guest agent
            // reads NANOVM_AGENT_VSOCK to switch its transport from
            // stdio to AF_VSOCK and connect to (HOST_CID, this port).
            cmdline
                .insert_str(format!("NANOVM_AGENT_VSOCK={VSOCK_HOST_PORT}"))
                .map_err(|e| VmError::Backend(format!("vsock agent cmdline: {e}")))?;
        }
        Ok(Self {
            guest_mem,
            kernel_load_addr: GuestAddress(Self::KERNEL_LOAD_ADDR),
            initrd_load_addr: None,
            cmdline,
        })
    }

    /// Like [`Self::from_config`] but skips the kernel-load-address
    /// floor and the kernel cmdline plumbing. Intended for the
    /// `flat_binary` boot mode — a hand-rolled real-mode program at
    /// GPA 0 doesn't need either, and the floor would reject the
    /// tiny guest sizes flat-binary tests use.
    pub(super) fn from_config_flat(cfg: &VmConfig) -> VmResult<Self> {
        let mem_size = cfg
            .memory_mib
            .checked_mul(1024 * 1024)
            .ok_or_else(|| VmError::Backend("memory size overflow".into()))?;
        let mem_len = usize::try_from(mem_size)
            .map_err(|_| VmError::Backend(format!("memory size {mem_size} does not fit usize")))?;
        if mem_len == 0 {
            return Err(VmError::Backend(
                "vm-kvm: flat_binary mode requires memory_mib >= 1".into(),
            ));
        }
        let guest_mem = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), mem_len)])
            .map_err(|e| VmError::Backend(format!("guest memory layout: {e}")))?;
        let cmdline = Cmdline::new(Self::CMDLINE_CAPACITY)
            .map_err(|e| VmError::Backend(format!("kernel cmdline capacity: {e}")))?;
        Ok(Self {
            guest_mem,
            kernel_load_addr: GuestAddress(0),
            initrd_load_addr: None,
            cmdline,
        })
    }

    /// Tell the guest its TSC frequency.
    ///
    /// Otherwise the guest measures it against the emulated PIT, which fails
    /// when the host is busy. The guest then drops the TSC and falls back to
    /// 10 ms `jiffies` timekeeping for the rest of its life, forks included.
    /// A value the caller put on the command line wins.
    pub(super) fn set_tsc_khz(&mut self, khz: u32) -> VmResult<()> {
        if self.cmdline_string()?.contains("tsc_early_khz=") {
            return Ok(());
        }
        self.cmdline
            .insert_str(format!("tsc_early_khz={khz}"))
            .map_err(|e| VmError::Backend(format!("tsc cmdline: {e}")))
    }

    fn cmdline_size(&self) -> VmResult<usize> {
        self.cmdline
            .as_cstring()
            .map(|cmdline| cmdline.as_bytes_with_nul().len())
            .map_err(|e| VmError::Backend(format!("kernel cmdline CString: {e}")))
    }

    pub(super) fn cmdline_string(&self) -> VmResult<String> {
        self.cmdline
            .as_cstring()
            .map_err(|e| VmError::Backend(format!("kernel cmdline CString: {e}")))
            .and_then(|cmdline| {
                cmdline
                    .into_string()
                    .map_err(|e| VmError::Backend(format!("kernel cmdline UTF-8: {e}")))
            })
    }

    pub(super) fn memory_size_bytes(&self) -> u64 {
        self.guest_mem.last_addr().raw_value() + 1
    }

    pub(super) fn from_snapshot(guest_mem: GuestMemoryMmap, manifest: &Manifest) -> VmResult<Self> {
        let mut cmdline = Cmdline::new(KvmBootPlan::CMDLINE_CAPACITY)
            .map_err(|e| VmError::Backend(format!("kernel cmdline capacity: {e}")))?;
        if !manifest.kernel_cmdline.is_empty() {
            cmdline
                .insert_str(&manifest.kernel_cmdline)
                .map_err(|e| VmError::Backend(format!("restore kernel cmdline: {e}")))?;
        }
        Ok(Self {
            guest_mem,
            kernel_load_addr: GuestAddress(0),
            initrd_load_addr: None,
            cmdline,
        })
    }

    pub(super) fn open_kvm() -> VmResult<Kvm> {
        Kvm::new().map_err(|e| VmError::Backend(format!("open /dev/kvm: {e}")))
    }
}

fn configure_linux_boot(
    guest_mem: &GuestMemoryMmap,
    setup_header: Option<setup_header>,
    cmdline_addr: GuestAddress,
    cmdline_size: usize,
    initrd: Option<(GuestAddress, usize)>,
) -> VmResult<()> {
    let mut params = boot_params::default();
    if let Some(header) = setup_header {
        params.hdr = header;
    }
    params.hdr.type_of_loader = KERNEL_LOADER_OTHER;
    params.hdr.boot_flag = KERNEL_BOOT_FLAG_MAGIC;
    params.hdr.header = KERNEL_HDR_MAGIC;
    params.hdr.kernel_alignment = KERNEL_MIN_ALIGNMENT_BYTES;
    params.hdr.cmd_line_ptr = u32::try_from(cmdline_addr.raw_value())
        .map_err(|_| VmError::Backend("vm-kvm: cmdline address does not fit boot params".into()))?;
    params.hdr.cmdline_size = u32::try_from(cmdline_size)
        .map_err(|_| VmError::Backend("vm-kvm: cmdline size does not fit boot params".into()))?;
    if let Some((addr, size)) = initrd {
        // The 32-bit ramdisk fields only reach 4 GiB; our guests are
        // far smaller, and load_initrd places the image well under
        // that, but check anyway so a future large-RAM guest fails
        // loudly instead of truncating the pointer.
        params.hdr.ramdisk_image = u32::try_from(addr.raw_value()).map_err(|_| {
            VmError::Backend("vm-kvm: initrd address does not fit boot params".into())
        })?;
        params.hdr.ramdisk_size = u32::try_from(size)
            .map_err(|_| VmError::Backend("vm-kvm: initrd size does not fit boot params".into()))?;
    }
    add_e820_entry(&mut params, 0, SYSTEM_MEM_START, E820_RAM)?;
    add_e820_entry(
        &mut params,
        SYSTEM_MEM_START,
        SYSTEM_MEM_SIZE,
        E820_RESERVED,
    )?;
    let mem_end = guest_mem.last_addr().raw_value() + 1;
    if mem_end > HIMEM_START {
        add_e820_entry(&mut params, HIMEM_START, mem_end - HIMEM_START, E820_RAM)?;
    }
    LinuxBootConfigurator::write_bootparams(
        &BootParams::new(&params, GuestAddress(ZERO_PAGE_START)),
        guest_mem,
    )
    .map_err(|e| VmError::Backend(format!("write Linux boot params: {e}")))
}

fn add_e820_entry(params: &mut boot_params, addr: u64, size: u64, mem_type: u32) -> VmResult<()> {
    if usize::from(params.e820_entries) >= params.e820_table.len() {
        return Err(VmError::Backend("vm-kvm: e820 table is full".into()));
    }
    let entry = &mut params.e820_table[usize::from(params.e820_entries)];
    entry.addr = addr;
    entry.size = size;
    entry.type_ = mem_type;
    params.e820_entries += 1;
    Ok(())
}

/// Read an initramfs from `path` and copy it into guest RAM as high
/// as it'll fit, page-aligned. Returns `(load_addr, size)` for the
/// caller to stuff into the boot params' ramdisk fields.
///
/// Placing it high keeps it clear of the kernel image (loaded at
/// `KERNEL_LOAD_ADDR`), the cmdline, and the zero page — all of
/// which live low. The kernel relocates/unpacks it during early
/// boot, so the exact address only needs to be valid RAM the kernel
/// won't clobber before it consumes the ramdisk.
fn load_initrd(
    guest_mem: &GuestMemoryMmap,
    path: &std::path::Path,
    kernel_end: u64,
) -> VmResult<(GuestAddress, usize)> {
    let file = std::fs::File::open(path)
        .map_err(|e| VmError::Backend(format!("read initrd {}: {e}", path.display())))?;
    let meta = file
        .metadata()
        .map_err(|e| VmError::Backend(format!("stat initrd {}: {e}", path.display())))?;
    if !meta.is_file() {
        return Err(VmError::Backend(
            "vm-kvm: expected a regular initrd file".into(),
        ));
    }
    copy_initrd(guest_mem, file, meta.len(), kernel_end)
}

// The vCPU has not started. Abort boot on a short or growing image so a
// partially copied ramdisk can never be handed to the guest.
fn copy_initrd(
    guest_mem: &GuestMemoryMmap,
    mut source: impl std::io::Read,
    length: u64,
    kernel_end: u64,
) -> VmResult<(GuestAddress, usize)> {
    let size =
        usize::try_from(length).map_err(|_| VmError::Backend("initrd size overflow".into()))?;
    if size == 0 {
        return Err(VmError::Backend("vm-kvm: initrd is empty".into()));
    }
    let mem_end = guest_mem.last_addr().raw_value() + 1;
    // Page-align the load address down from the top of RAM.
    let raw = mem_end
        .checked_sub(size as u64)
        .ok_or_else(|| VmError::Backend("vm-kvm: initrd larger than guest memory".into()))?;
    let load_addr = raw & !(PAGE_SIZE - 1);
    if load_addr < kernel_end.max(HIMEM_START) {
        return Err(VmError::Backend(format!(
            "vm-kvm: initrd ({size} bytes) overlaps kernel ending at {kernel_end:#x} \
             in a {mem_end:#x}-byte guest",
        )));
    }
    // Do not retain a second, image-sized allocation during boot.
    let mut buffer = vec![0u8; size.min(256 * 1024)];
    let mut offset = 0;
    while offset < size {
        let count = buffer.len().min(size - offset);
        source
            .read_exact(&mut buffer[..count])
            .map_err(|e| VmError::Backend(format!("read initrd at {offset}: {e}")))?;
        guest_mem
            .write_slice(&buffer[..count], GuestAddress(load_addr + offset as u64))
            .map_err(|e| VmError::Backend(format!("write initrd into guest memory: {e}")))?;
        offset += count;
    }
    match source.read_exact(&mut buffer[..1]) {
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {}
        Err(e) => return Err(VmError::Backend(format!("check initrd length: {e}"))),
        Ok(()) => return Err(VmError::Backend("initrd grew during boot".into())),
    }
    Ok((GuestAddress(load_addr), size))
}

/// TSC frequency a new vCPU runs at, or `None` if KVM cannot report it.
///
/// Read from a throwaway vCPU, because the kernel command line is written
/// before the VM's own vCPU exists.
pub(super) fn vcpu_tsc_khz(kvm: &Kvm) -> Option<u32> {
    let vm = kvm.create_vm().ok()?;
    let khz = vm.create_vcpu(0).ok()?.get_tsc_khz().ok()?;
    (khz > 0).then_some(khz)
}

pub(super) fn configure_boot_vcpu(
    kvm: &Kvm,
    vcpu: &mut VcpuFd,
    guest_mem: &GuestMemoryMmap,
    entry_point: GuestAddress,
) -> VmResult<()> {
    let cpuid = kvm
        .get_supported_cpuid(KVM_MAX_CPUID_ENTRIES)
        .map_err(|e| VmError::Backend(format!("get supported CPUID: {e}")))?;
    vcpu.set_cpuid2(&cpuid)
        .map_err(|e| VmError::Backend(format!("set CPUID: {e}")))?;
    setup_fpu(vcpu)?;
    setup_regs(vcpu, entry_point)?;
    setup_sregs(guest_mem, vcpu)?;
    Ok(())
}

/// Bring up a vCPU in 16-bit real mode at `CS:base=0, selector=0,
/// rip=entry_point`. Mirrors what the `hello_kvm` example does for
/// the raw kvm-ioctls path, just shared through the Hypervisor
/// trait. Skips the protected-mode / long-mode / paging setup
/// `setup_sregs` does for kernel boots — propagating that to a
/// hand-rolled real-mode binary would leave the vCPU unable to
/// execute the program at GPA 0.
pub(super) fn configure_boot_vcpu_realmode(
    kvm: &Kvm,
    vcpu: &mut VcpuFd,
    entry_point: GuestAddress,
) -> VmResult<()> {
    let cpuid = kvm
        .get_supported_cpuid(KVM_MAX_CPUID_ENTRIES)
        .map_err(|e| VmError::Backend(format!("get supported CPUID: {e}")))?;
    vcpu.set_cpuid2(&cpuid)
        .map_err(|e| VmError::Backend(format!("set CPUID: {e}")))?;
    setup_fpu(vcpu)?;
    let mut sregs = vcpu
        .get_sregs()
        .map_err(|e| VmError::Backend(format!("get sregs (realmode): {e}")))?;
    sregs.cs.base = 0;
    sregs.cs.selector = 0;
    vcpu.set_sregs(&sregs)
        .map_err(|e| VmError::Backend(format!("set sregs (realmode): {e}")))?;
    let regs = kvm_regs {
        rip: entry_point.raw_value(),
        rflags: 0x2,
        ..Default::default()
    };
    vcpu.set_regs(&regs)
        .map_err(|e| VmError::Backend(format!("set regs (realmode): {e}")))?;
    Ok(())
}

fn setup_fpu(vcpu: &VcpuFd) -> VmResult<()> {
    let fpu = kvm_fpu {
        fcw: 0x37f,
        mxcsr: 0x1f80,
        ..Default::default()
    };
    vcpu.set_fpu(&fpu)
        .map_err(|e| VmError::Backend(format!("set FPU registers: {e}")))
}

fn setup_regs(vcpu: &VcpuFd, entry_point: GuestAddress) -> VmResult<()> {
    let regs = kvm_regs {
        rflags: 0x2,
        rip: entry_point.raw_value(),
        rsp: BOOT_STACK_POINTER,
        rbp: BOOT_STACK_POINTER,
        rsi: ZERO_PAGE_START,
        ..Default::default()
    };
    vcpu.set_regs(&regs)
        .map_err(|e| VmError::Backend(format!("set base registers: {e}")))
}

fn setup_sregs(guest_mem: &GuestMemoryMmap, vcpu: &VcpuFd) -> VmResult<()> {
    let mut sregs = vcpu
        .get_sregs()
        .map_err(|e| VmError::Backend(format!("get special registers: {e}")))?;
    configure_segments_and_sregs(guest_mem, &mut sregs)?;
    setup_page_tables(guest_mem, &mut sregs)?;
    vcpu.set_sregs(&sregs)
        .map_err(|e| VmError::Backend(format!("set special registers: {e}")))
}

fn configure_segments_and_sregs(
    guest_mem: &GuestMemoryMmap,
    sregs: &mut kvm_sregs,
) -> VmResult<()> {
    let gdt_table = [
        gdt_entry(0, 0, 0),
        gdt_entry(0xa09b, 0, 0xfffff),
        gdt_entry(0xc093, 0, 0xfffff),
        gdt_entry(0x808b, 0, 0xfffff),
    ];
    let code_seg = kvm_segment_from_gdt(gdt_table[1], 1);
    let data_seg = kvm_segment_from_gdt(gdt_table[2], 2);
    let tss_seg = kvm_segment_from_gdt(gdt_table[3], 3);

    write_gdt_table(&gdt_table, guest_mem)?;
    sregs.gdt.base = BOOT_GDT_OFFSET;
    sregs.gdt.limit = u16::try_from(mem::size_of_val(&gdt_table) - 1)
        .map_err(|_| VmError::Backend("vm-kvm: GDT limit overflow".into()))?;

    write_idt_value(0, guest_mem)?;
    sregs.idt.base = BOOT_IDT_OFFSET;
    sregs.idt.limit = u16::try_from(mem::size_of::<u64>() - 1)
        .map_err(|_| VmError::Backend("vm-kvm: IDT limit overflow".into()))?;

    sregs.cs = code_seg;
    sregs.ds = data_seg;
    sregs.es = data_seg;
    sregs.fs = data_seg;
    sregs.gs = data_seg;
    sregs.ss = data_seg;
    sregs.tr = tss_seg;
    sregs.cr0 |= X86_CR0_PE;
    sregs.efer |= EFER_LME | EFER_LMA;
    Ok(())
}

fn write_gdt_table(table: &[u64], guest_mem: &GuestMemoryMmap) -> VmResult<()> {
    let boot_gdt_addr = GuestAddress(BOOT_GDT_OFFSET);
    for (index, entry) in table.iter().enumerate() {
        let addr = guest_mem
            .checked_offset(boot_gdt_addr, index * mem::size_of::<u64>())
            .ok_or_else(|| VmError::Backend("vm-kvm: GDT write overflow".into()))?;
        guest_mem
            .write_obj(*entry, addr)
            .map_err(|e| VmError::Backend(format!("write GDT entry {index}: {e}")))?;
    }
    Ok(())
}

fn write_idt_value(value: u64, guest_mem: &GuestMemoryMmap) -> VmResult<()> {
    guest_mem
        .write_obj(value, GuestAddress(BOOT_IDT_OFFSET))
        .map_err(|e| VmError::Backend(format!("write IDT: {e}")))
}

fn setup_page_tables(guest_mem: &GuestMemoryMmap, sregs: &mut kvm_sregs) -> VmResult<()> {
    let boot_pml4_addr = GuestAddress(PML4_START);
    let boot_pdpte_addr = GuestAddress(PDPTE_START);
    let boot_pde_addr = GuestAddress(PDE_START);

    guest_mem
        .write_obj(boot_pdpte_addr.raw_value() | 0x03, boot_pml4_addr)
        .map_err(|e| VmError::Backend(format!("write PML4 entry: {e}")))?;
    guest_mem
        .write_obj(boot_pde_addr.raw_value() | 0x03, boot_pdpte_addr)
        .map_err(|e| VmError::Backend(format!("write PDPTE entry: {e}")))?;
    for index in 0..512u64 {
        guest_mem
            .write_obj((index << 21) | 0x83, GuestAddress(PDE_START + (index * 8)))
            .map_err(|e| VmError::Backend(format!("write PDE entry {index}: {e}")))?;
    }

    sregs.cr3 = boot_pml4_addr.raw_value();
    sregs.cr4 |= X86_CR4_PAE;
    sregs.cr0 |= X86_CR0_PG | X86_CR0_ET;
    Ok(())
}

pub(super) const SERIAL_PORT_BASE: u16 = 0x3f8;
/// Guest-physical base of the virtio-MMIO vsock device register
/// window. Chosen well above guest RAM (≤128 MiB here) in the
/// PCI-hole area, so accesses miss every memory slot and KVM
/// delivers them as MMIO exits. Matches the `virtio_mmio.device=`
/// cmdline param `from_config` appends.
pub(super) const VSOCK_MMIO_BASE: u64 = 0xd000_0000;
/// Size of the vsock device's MMIO register window (one page; the
/// register block + config space fit well within 0x1000).
pub(super) const VSOCK_MMIO_SIZE: u64 = 0x1000;
/// IRQ (GSI) the vsock device raises. Advertised to the guest via
/// the `virtio_mmio.device=` cmdline param.
pub(super) const VSOCK_MMIO_IRQ: u32 = 5;
/// Guest page size. Used to page-align the initramfs load address.
pub(super) const PAGE_SIZE: u64 = 0x1000;
const BOOT_STACK_POINTER: u64 = 0x8ff0;
const CMDLINE_START: u64 = 0x20_000;
const ZERO_PAGE_START: u64 = 0x7000;
const HIMEM_START: u64 = 0x10_0000;
/// Offset of the 64-bit entry point (`startup_64`) from the start of
/// the protected-mode kernel in a bzImage. The Linux x86 boot
/// protocol places the 32-bit entry (`startup_32`) at offset 0 and
/// the 64-bit entry at offset 0x200 (see
/// `arch/x86/boot/compressed/head_64.S`). Since vm-kvm hands the
/// vCPU to KVM already in long mode, we must enter at `startup_64`,
/// not `startup_32` — `linux-loader` returns the load base in
/// `kernel_load`, so we add this offset ourselves.
const BZIMAGE_64BIT_ENTRY_OFFSET: u64 = 0x200;
const SYSTEM_MEM_START: u64 = 0x9fc00;
const SYSTEM_MEM_SIZE: u64 = HIMEM_START - SYSTEM_MEM_START;
const KVM_TSS_ADDRESS: u64 = 0xfffb_d000;
const KERNEL_BOOT_FLAG_MAGIC: u16 = 0xaa55;
const KERNEL_HDR_MAGIC: u32 = 0x5372_6448;
const KERNEL_LOADER_OTHER: u8 = 0xff;
const KERNEL_MIN_ALIGNMENT_BYTES: u32 = 0x0100_0000;
const E820_RAM: u32 = 1;
const E820_RESERVED: u32 = 2;
const BOOT_GDT_OFFSET: u64 = 0x500;
const BOOT_IDT_OFFSET: u64 = 0x520;
const PML4_START: u64 = 0x9000;
const PDPTE_START: u64 = 0xa000;
const PDE_START: u64 = 0xb000;
const EFER_LMA: u64 = 0x400;
const EFER_LME: u64 = 0x100;
const X86_CR0_PE: u64 = 0x1;
const X86_CR0_ET: u64 = 0x10;
const X86_CR0_PG: u64 = 0x8000_0000;
const X86_CR4_PAE: u64 = 0x20;

fn gdt_entry(flags: u16, base: u32, limit: u32) -> u64 {
    ((u64::from(base) & 0xff00_0000) << 32)
        | ((u64::from(flags) & 0x0000_f0ff) << 40)
        | ((u64::from(limit) & 0x000f_0000) << 32)
        | ((u64::from(base) & 0x00ff_ffff) << 16)
        | (u64::from(limit) & 0x0000_ffff)
}

fn get_base(entry: u64) -> u64 {
    ((entry & 0xff00_0000_0000_0000) >> 32)
        | ((entry & 0x0000_00ff_0000_0000) >> 16)
        | ((entry & 0x0000_0000_ffff_0000) >> 16)
}

fn get_limit(entry: u64) -> u32 {
    let limit =
        ((((entry) & 0x000f_0000_0000_0000) >> 32) | ((entry) & 0x0000_0000_0000_ffff)) as u32;
    if get_g(entry) == 0 {
        limit
    } else {
        (limit << 12) | 0x0fff
    }
}

fn get_g(entry: u64) -> u8 {
    ((entry & 0x0080_0000_0000_0000) >> 55) as u8
}

fn get_db(entry: u64) -> u8 {
    ((entry & 0x0040_0000_0000_0000) >> 54) as u8
}

fn get_l(entry: u64) -> u8 {
    ((entry & 0x0020_0000_0000_0000) >> 53) as u8
}

fn get_avl(entry: u64) -> u8 {
    ((entry & 0x0010_0000_0000_0000) >> 52) as u8
}

fn get_p(entry: u64) -> u8 {
    ((entry & 0x0000_8000_0000_0000) >> 47) as u8
}

fn get_dpl(entry: u64) -> u8 {
    ((entry & 0x0000_6000_0000_0000) >> 45) as u8
}

fn get_s(entry: u64) -> u8 {
    ((entry & 0x0000_1000_0000_0000) >> 44) as u8
}

fn get_type(entry: u64) -> u8 {
    ((entry & 0x0000_0f00_0000_0000) >> 40) as u8
}

fn kvm_segment_from_gdt(entry: u64, table_index: u8) -> kvm_segment {
    kvm_segment {
        base: get_base(entry),
        limit: get_limit(entry),
        selector: u16::from(table_index) * 8,
        type_: get_type(entry),
        present: get_p(entry),
        dpl: get_dpl(entry),
        db: get_db(entry),
        s: get_s(entry),
        l: get_l(entry),
        g: get_g(entry),
        avl: get_avl(entry),
        padding: 0,
        unusable: if get_p(entry) == 0 { 1 } else { 0 },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn initrd_stream_has_bounded_reads_and_preserves_page_layout() {
        struct Limited<'a>(&'a [u8]);
        impl std::io::Read for Limited<'_> {
            fn read(&mut self, dst: &mut [u8]) -> std::io::Result<usize> {
                assert!(dst.len() <= 256 * 1024);
                let n = dst.len().min(8191);
                self.0.read(&mut dst[..n])
            }
        }
        let mem = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 8 << 20)]).unwrap();
        let bytes: Vec<_> = (0..=255u8).cycle().take(512 * 1024 + 31).collect();
        let (addr, size) = copy_initrd(&mem, Limited(&bytes), bytes.len() as u64, 3 << 20).unwrap();
        assert_eq!(
            addr.raw_value(),
            ((8 << 20) - bytes.len() as u64) & !(PAGE_SIZE - 1)
        );
        let mut got = vec![0; size + 1];
        mem.read_slice(&mut got, addr).unwrap();
        assert_eq!(got.pop(), Some(0));
        assert_eq!(got, bytes);
    }

    #[test]
    fn initrd_cannot_overwrite_the_loaded_kernel_after_alignment() {
        let mem = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 8 << 20)]).unwrap();
        let source = std::io::repeat(1);
        let err = copy_initrd(&mem, source, (6 << 20) - 1, (2 << 20) + 1).unwrap_err();
        assert!(err.to_string().contains("overlaps kernel"));
        assert_eq!(mem.read_obj::<u8>(GuestAddress(2 << 20)).unwrap(), 0);
    }

    #[test]
    fn initrd_stream_rejects_inconsistent_or_impossible_lengths() {
        let mem = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 8 << 20)]).unwrap();
        for len in [0, 1, 3, 8 << 20, u64::MAX] {
            assert!(copy_initrd(&mem, &[1, 2][..], len, 3 << 20).is_err());
        }
    }

    #[test]
    fn tsc_frequency_is_added_once_and_yields_to_the_caller() {
        let mut plan = KvmBootPlan::from_config(&VmConfig::default()).expect("plan");
        plan.set_tsc_khz(1_600_000).expect("set");
        plan.set_tsc_khz(1_700_000).expect("set again");
        let cmdline = plan.cmdline_string().expect("cmdline");
        assert!(cmdline.contains("tsc_early_khz=1600000"), "{cmdline}");
        assert!(!cmdline.contains("1700000"), "{cmdline}");
    }

    #[test]
    fn boot_plan_derives_memory_and_cmdline() {
        let plan = KvmHypervisor::boot_plan(&VmConfig {
            memory_mib: 64,
            cmdline: "foo=bar".into(),
            ..VmConfig::default()
        })
        .expect("boot plan");
        let cmdline = plan.cmdline.as_cstring().expect("cmdline CString");
        let cmdline = cmdline.to_str().expect("utf-8 cmdline");
        assert_eq!(plan.memory_size_bytes(), 64 * 1024 * 1024);
        assert_eq!(plan.kernel_load_addr, GuestAddress(0x20_0000));
        assert!(plan.initrd_load_addr.is_none());
        assert!(cmdline.contains("console=ttyS0"));
        assert!(cmdline.contains("reboot=k"));
        assert!(cmdline.contains("foo=bar"));
    }

    #[test]
    fn configure_linux_boot_writes_zero_page_and_e820() {
        let plan = KvmHypervisor::boot_plan(&VmConfig {
            memory_mib: 64,
            ..VmConfig::default()
        })
        .expect("boot plan");
        let cmdline_size = plan.cmdline_size().expect("cmdline size");
        configure_linux_boot(
            &plan.guest_mem,
            Some(setup_header::default()),
            GuestAddress(CMDLINE_START),
            cmdline_size,
            None,
        )
        .expect("boot params");
        let params: boot_params = plan
            .guest_mem
            .read_obj(GuestAddress(ZERO_PAGE_START))
            .expect("read zero page");
        let boot_flag = params.hdr.boot_flag;
        let header = params.hdr.header;
        let cmd_line_ptr = params.hdr.cmd_line_ptr;
        let header_cmdline_size = params.hdr.cmdline_size;
        let e820_entries = params.e820_entries;
        let entry0_addr = params.e820_table[0].addr;
        let entry0_type = params.e820_table[0].type_;
        let entry1_addr = params.e820_table[1].addr;
        let entry1_type = params.e820_table[1].type_;
        let entry2_addr = params.e820_table[2].addr;
        let entry2_type = params.e820_table[2].type_;
        assert_eq!(boot_flag, KERNEL_BOOT_FLAG_MAGIC);
        assert_eq!(header, KERNEL_HDR_MAGIC);
        assert_eq!(cmd_line_ptr, CMDLINE_START as u32);
        assert_eq!(header_cmdline_size, cmdline_size as u32);
        assert_eq!(e820_entries, 3);
        assert_eq!(entry0_addr, 0);
        assert_eq!(entry0_type, E820_RAM);
        assert_eq!(entry1_addr, SYSTEM_MEM_START);
        assert_eq!(entry1_type, E820_RESERVED);
        assert_eq!(entry2_addr, HIMEM_START);
        assert_eq!(entry2_type, E820_RAM);
    }
}
