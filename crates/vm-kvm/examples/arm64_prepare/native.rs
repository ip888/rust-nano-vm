use super::{setup, BootPlan, Step};
use kvm_bindings::*;
use kvm_ioctls::{Cap, Kvm, VcpuFd};
use std::mem::offset_of;

fn attr(group: u32, kind: u32, addr: u64) -> kvm_device_attr {
    kvm_device_attr {
        group,
        attr: kind.into(),
        addr,
        flags: 0,
    }
}

fn write(cpu: &VcpuFd, offset: usize, value: u64) -> Result<(), String> {
    // KVM_REG_ARM_CORE offsets are indices into an array of u32.
    let index = (offset_of!(kvm_regs, regs) + offset) / 4;
    let id = KVM_REG_ARM64 | KVM_REG_SIZE_U64 | u64::from(KVM_REG_ARM_CORE) | index as u64;
    let bytes = value.to_le_bytes();
    let mut read = [0; 8];
    if cpu.set_one_reg(id, &bytes).map_err(|e| e.to_string())? != 8
        || cpu.get_one_reg(id, &mut read).map_err(|e| e.to_string())? != 8
        || bytes != read
    {
        return Err(format!("core register {id:#x} readback mismatch"));
    }
    Ok(())
}

pub(super) fn initialize(plan: &BootPlan) -> Result<(), String> {
    use Step::*;
    let kvm = Kvm::new().map_err(|e| format!("open KVM: {e}"))?;
    if kvm.get_api_version() != 12
        || !kvm.check_extension(Cap::OneReg)
        || !kvm.check_extension(Cap::ArmPsci02)
    {
        return Err("require KVM API 12, ONE_REG and PSCI 0.2".into());
    }
    let vm = kvm.create_vm().map_err(|e| format!("create VM: {e}"))?;
    let mut vcpu = None;
    let mut device = None;
    setup(plan, |step| {
        let cpu = || vcpu.as_ref().ok_or("missing CPU");
        let gic = || device.as_ref().ok_or("missing VGIC");
        // Attribute pointers borrow their exact-width values for one synchronous ioctl.
        match step {
            Cpu0Psci02 => {
                let mut target = kvm_vcpu_init::default();
                vm.get_preferred_target(&mut target)
                    .map_err(|e| e.to_string())?;
                target.features[0] |= 1 << KVM_ARM_VCPU_PSCI_0_2;
                let fd = vm.create_vcpu(0).map_err(|e| e.to_string())?;
                fd.vcpu_init(&target).map_err(|e| e.to_string())?;
                vcpu = Some(fd);
            }
            GicV3 => {
                device = Some(
                    vm.create_device(&mut kvm_create_device {
                        type_: kvm_device_type_KVM_DEV_TYPE_ARM_VGIC_V3,
                        flags: 0,
                        fd: 0,
                    })
                    .map_err(|e| e.to_string())?,
                );
            }
            Distributor(addr) | Redistributor(addr) => {
                let kind = if matches!(step, Distributor(_)) {
                    KVM_VGIC_V3_ADDR_TYPE_DIST
                } else {
                    KVM_VGIC_V3_ADDR_TYPE_REDIST
                };
                gic()?
                    .set_device_attr(&attr(
                        KVM_DEV_ARM_VGIC_GRP_ADDR,
                        kind,
                        (&raw const addr) as u64,
                    ))
                    .map_err(|e| e.to_string())?;
            }
            Irqs(count) => gic()?
                .set_device_attr(&attr(
                    KVM_DEV_ARM_VGIC_GRP_NR_IRQS,
                    0,
                    (&raw const count) as u64,
                ))
                .map_err(|e| e.to_string())?,
            VirtualTimer(irq) | PhysicalTimer(irq) => {
                let kind = if matches!(step, VirtualTimer(_)) {
                    KVM_ARM_VCPU_TIMER_IRQ_VTIMER
                } else {
                    KVM_ARM_VCPU_TIMER_IRQ_PTIMER
                };
                cpu()?
                    .set_device_attr(&attr(
                        KVM_ARM_VCPU_TIMER_CTRL,
                        kind,
                        (&raw const irq) as u64,
                    ))
                    .map_err(|e| e.to_string())?;
            }
            InitGic => gic()?
                .set_device_attr(&attr(
                    KVM_DEV_ARM_VGIC_GRP_CTRL,
                    KVM_DEV_ARM_VGIC_CTRL_INIT,
                    0,
                ))
                .map_err(|e| e.to_string())?,
            Entry { pc, pstate, x } => {
                write(cpu()?, offset_of!(user_pt_regs, pc), pc)?;
                write(cpu()?, offset_of!(user_pt_regs, pstate), pstate)?;
                for (i, value) in x.into_iter().enumerate() {
                    write(cpu()?, offset_of!(user_pt_regs, regs) + i * 8, value)?;
                }
            }
        }
        Ok(())
    })
}
