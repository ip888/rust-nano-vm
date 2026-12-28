//! Read-only diagnostics on the machine running the CLI.

use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Debug, clap::Args)]
pub(super) struct Options {
    /// Existing directory on the intended snapshot filesystem.
    #[arg(long, default_value = "/var/tmp")]
    snapshot_dir: PathBuf,
    /// Check space for one guest and one full snapshot, plus 768 MiB each.
    #[arg(long, default_value_t = 384, value_parser = clap::value_parser!(u32).range(1..))]
    memory_mib: u32,
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
pub(super) fn run(_: &Options) -> ExitCode {
    eprintln!("FAIL local guest checks require Linux x86-64. Run doctor on the KVM host.");
    ExitCode::FAILURE
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(super) fn run(options: &Options) -> ExitCode {
    use std::os::unix::fs::PermissionsExt;
    println!("Local Linux x86-64 host, {} MiB guest", options.memory_mib);
    let mut passed = true;
    for (label, result) in [
        ("KVM", linux::kvm()),
        ("RAM", linux::memory(options.memory_mib)),
        (
            "Snapshots",
            linux::disk(&options.snapshot_dir, options.memory_mib),
        ),
    ] {
        match result {
            Ok(detail) => println!("PASS {label}  {detail}"),
            Err(reason) => {
                eprintln!("FAIL {label}  {reason}");
                passed = false;
            }
        }
    }
    if std::fs::metadata("/dev/kvm").is_ok_and(|m| m.permissions().mode() & 0o002 != 0) {
        eprintln!("WARN /dev/kvm is world-writable. Review device access on shared hosts.");
    }
    if passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod linux {
    use rustix::fs::{access, statfs, statvfs, Access, StatVfsMountFlags};
    use std::path::Path;

    pub(super) fn kvm() -> Result<String, String> {
        let device = kvm_ioctls::Kvm::new().map_err(|err| {
            format!("cannot open /dev/kvm ({err}). Check virtualization support and device permissions.")
        })?;
        let version = device.get_api_version();
        if version != kvm_bindings::KVM_API_VERSION as i32 {
            return Err(format!("unexpected /dev/kvm API version {version}"));
        }
        Ok(format!("/dev/kvm API {version}"))
    }

    fn capacity(available: u64, memory: u32) -> Result<String, String> {
        let required = u64::from(memory) + 768;
        let detail =
            format!("{available} MiB available, {required} MiB requested including reserve");
        if available < required {
            Err(detail)
        } else {
            Ok(detail)
        }
    }

    fn available_mib(info: &str) -> Option<u64> {
        let line = info.lines().find_map(|l| l.strip_prefix("MemAvailable:"))?;
        let mut fields = line.split_whitespace();
        let kib = fields.next()?.parse::<u64>().ok()?;
        (fields.next()? == "kB").then_some(kib / 1024)
    }

    pub(super) fn memory(memory: u32) -> Result<String, String> {
        let info = std::fs::read_to_string("/proc/meminfo").map_err(|e| e.to_string())?;
        let available = available_mib(&info).ok_or("missing MemAvailable in /proc/meminfo")?;
        capacity(available, memory)
    }

    fn check_storage(kind: u32, files: u64, available: u64) -> Result<(), &'static str> {
        // Linux UAPI linux/magic.h. These filesystems share the RAM
        // budget that doctor already counted for the guest.
        const TMPFS_MAGIC: u32 = 0x0102_1994;
        const RAMFS_MAGIC: u32 = 0x8584_58f6;
        if matches!(kind, TMPFS_MAGIC | RAMFS_MAGIC) {
            return Err("memory-backed filesystem, select a disk-backed directory");
        }
        // Directory, manifest, VM config, memory, vCPU and machine state.
        // Some filesystems report zero total inodes for an unbounded pool.
        if files != 0 && available < 6 {
            return Err("insufficient free inodes for snapshot files");
        }
        Ok(())
    }

    pub(super) fn disk(path: &Path, memory: u32) -> Result<String, String> {
        if !path.is_dir() {
            return Err(format!("{} must be an existing directory", path.display()));
        }
        let describe = |e| format!("{} ({e})", path.display());
        access(path, Access::WRITE_OK | Access::EXEC_OK).map_err(describe)?;
        let fs = statvfs(path).map_err(describe)?;
        if fs.f_flag.contains(StatVfsMountFlags::RDONLY) {
            return Err(format!("{} is read-only", path.display()));
        }
        let kind = statfs(path).map_err(describe)?.f_type as u32;
        check_storage(kind, fs.f_files, fs.f_favail)
            .map_err(|reason| format!("{}  {reason}", path.display()))?;
        let free = fs.f_bavail.saturating_mul(fs.f_frsize) / (1024 * 1024);
        capacity(free, memory)
            .map(|detail| format!("{}  {detail}", path.display()))
            .map_err(|detail| format!("{}  {detail}", path.display()))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn uses_available_memory_and_rejects_missing_or_unknown_units() {
            assert_eq!(
                available_mib("MemFree: 0 kB\nMemAvailable: 2049 kB"),
                Some(2)
            );
            assert_eq!(available_mib("MemTotal: 4096 kB"), None);
            assert_eq!(available_mib("MemAvailable: 3 GB"), None);
        }

        #[test]
        fn reserve_is_inclusive_and_does_not_wrap() {
            assert!(capacity(1152, 384).is_ok());
            assert!(capacity(1151, 384).is_err());
            assert!(capacity(2048, u32::MAX).is_err());
        }

        #[test]
        fn disallows_ram_disks_and_insufficient_inode_capacity() {
            assert!(check_storage(0x0102_1994, 4096, 4096).is_err());
            assert!(check_storage(0x8584_58f6, 0, 0).is_err());
            assert!(check_storage(0xef53, 4096, 0).is_err());
            assert!(check_storage(0xef53, 4096, 5).is_err());
            assert!(check_storage(0xef53, 4096, 6).is_ok());
            assert!(check_storage(0xef53, 0, 0).is_ok());
        }

        #[test]
        fn rejects_file_instead_of_snapshot_directory() {
            assert!(disk(Path::new("/proc/self/status"), 1).is_err());
        }
    }
}
