//! Explicit, allocation-only Linux AArch64 KVM probe. See docs/arm64-kvm.md.
//! No guest RAM, kernel, register payload, device register setup or KVM_RUN.

use clap::Parser;
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "arm64_probe",
    bin_name = "arm64_probe",
    about = "Linux ARM64 KVM initialization check. Does not run guest code."
)]
struct Options {
    /// Initialize one temporary vCPU on this authorized host.
    #[arg(long, required = true)]
    probe: bool,
    /// Also require creation of a temporary in-kernel GICv3 device.
    #[arg(long)]
    gicv3: bool,
}

fn main() -> ExitCode {
    let Options { probe: true, gicv3 } = Options::parse() else {
        return ExitCode::from(2);
    };
    match probe(gicv3) {
        Ok(target) => {
            if gicv3 {
                println!("Created and released ARM VGICv3. Interrupt delivery untested.");
            }
            println!("Linux ARM64 KVM API 12, initialized vCPU target {target}, resources released. No guest boot or snapshot tested.");
            ExitCode::SUCCESS
        }
        Err(reason) => {
            eprintln!("ARM64 probe unavailable. {reason}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn probe(_gicv3: bool) -> Result<u32, String> {
    Err("Use a native Linux ARM64 build on an authorized Linux ARM64 host.".into())
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn requirements(api: i32, one_reg: bool, psci: bool) -> Result<(), String> {
    if api != 12 {
        return Err(format!("Expected KVM API 12, got {api}."));
    }
    if !one_reg {
        return Err("Missing KVM_CAP_ONE_REG for register access.".into());
    }
    if !psci {
        return Err("Missing KVM_CAP_ARM_PSCI_0_2 for CPU power management.".into());
    }
    Ok(())
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn probe(gicv3: bool) -> Result<u32, String> {
    use kvm_bindings::{kvm_vcpu_init, KVM_ARM_VCPU_PSCI_0_2};
    use kvm_ioctls::{Cap, Kvm};

    let kvm = Kvm::new().map_err(|e| format!("Cannot open /dev/kvm with current access. {e}"))?;
    requirements(
        kvm.get_api_version(),
        kvm.check_extension(Cap::OneReg),
        kvm.check_extension(Cap::ArmPsci02),
    )?;
    let vm = kvm
        .create_vm()
        .map_err(|e| format!("KVM_CREATE_VM failed. {e}"))?;
    let mut init = kvm_vcpu_init::default();
    vm.get_preferred_target(&mut init)
        .map_err(|e| format!("KVM_ARM_PREFERRED_TARGET failed. {e}"))?;
    init.features[0] |= 1 << KVM_ARM_VCPU_PSCI_0_2;
    let cpu = vm
        .create_vcpu(0)
        .map_err(|e| format!("KVM_CREATE_VCPU failed. {e}"))?;
    cpu.vcpu_init(&init)
        .map_err(|e| format!("KVM_ARM_VCPU_INIT failed. {e}"))?;
    if gicv3 {
        use kvm_bindings::{kvm_create_device, kvm_device_type_KVM_DEV_TYPE_ARM_VGIC_V3};
        // Request an actual device FD. TEST mode does not return an owned FD.
        let _gic = vm
            .create_device(&mut kvm_create_device {
                type_: kvm_device_type_KVM_DEV_TYPE_ARM_VGIC_V3,
                fd: 0,
                flags: 0,
            })
            .map_err(|e| format!("KVM_CREATE_DEVICE ARM VGICv3 failed. {e}"))?;
    }
    Ok(init.target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_opt_in_only() {
        assert!(Options::try_parse_from(["arm64_probe"]).is_err());
        assert!(Options::try_parse_from(["arm64_probe", "--gicv3"]).is_err());
        assert!(
            Options::try_parse_from(["arm64_probe", "--probe", "--gicv3"])
                .unwrap()
                .gicv3
        );
        assert!(
            !Options::try_parse_from(["arm64_probe", "--probe"])
                .unwrap()
                .gicv3
        );
        assert!(Options::try_parse_from(["--probe"]).is_err());
        assert!(Options::try_parse_from(["arm64_probe", "--probe", "extra"]).is_err());
        assert!(
            Options::try_parse_from(["arm64_probe", "--probe"])
                .unwrap()
                .probe
        );
    }

    #[test]
    fn require_both_extensions_and_api_12() {
        for api in [-1, 11, 12, 13] {
            for registers in [false, true] {
                for psci in [false, true] {
                    assert_eq!(
                        requirements(api, registers, psci).is_ok(),
                        api == 12 && registers && psci
                    );
                }
            }
        }
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn reject_other_targets_even_if_kvm_exists() {
        assert!(probe(true).unwrap_err().contains("native Linux ARM64"));
    }
}
