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
    let mut partial = false;
    match linux::cgroup_memory(|reason| {
        partial = true;
        eprintln!("WARN Incomplete cgroup memory check ({reason})");
    }) {
        Ok(Some(mib)) if partial => {
            let required = linux::required_mib(options.memory_mib);
            if mib < required {
                eprintln!(
                    "FAIL Visible cgroup v2  at most {mib} MiB available, {required} MiB required"
                );
                passed = false;
            } else {
                eprintln!(
                    "WARN Visible cgroup v2  at most {mib} MiB available, actual headroom unknown"
                );
            }
        }
        Ok(Some(mib)) => match linux::capacity(mib, options.memory_mib) {
            Ok(detail) => println!("PASS Visible cgroup v2  {detail}"),
            Err(detail) => {
                eprintln!("FAIL Visible cgroup v2  {detail}");
                passed = false;
            }
        },
        Ok(None) => println!("INFO No visible cgroup v2 memory.max limit"),
        Err(reason) => eprintln!("WARN Cgroup memory headroom unknown ({reason})"),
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

    pub(super) fn required_mib(memory: u32) -> u64 {
        u64::from(memory) + 768
    }

    pub(super) fn capacity(available: u64, memory: u32) -> Result<String, String> {
        let required = required_mib(memory);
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

    // A limit may be set on the container, a parent slice, or both.
    // Each parent's current usage includes siblings, so compare headroom
    // at each level instead of subtracting leaf usage from the lowest max.
    fn level_headroom(
        level: &Path,
        read: &impl Fn(&Path) -> std::io::Result<String>,
        incomplete: &mut Option<String>,
    ) -> Result<Option<u64>, String> {
        let maximum = match read(&level.join("memory.max")) {
            Ok(value) => value,
            Err(e) if level.as_os_str().is_empty() && e.kind() == std::io::ErrorKind::NotFound => {
                // Only a real hierarchy root with memory accounting available
                // can legitimately omit its own limit.
                let controllers = read(Path::new("cgroup.controllers"))
                    .map_err(|e| format!("cannot read cgroup.controllers ({e})"))?;
                if controllers.split_whitespace().any(|name| name == "memory") {
                    return Ok(None);
                }
                return Err("memory controller unavailable".into());
            }
            Err(e) => return Err(format!("cannot read memory.max ({e})")),
        };
        if maximum.trim() == "max" {
            return Ok(None);
        }
        let limit: u64 = maximum.trim().parse().map_err(|_| "invalid memory.max")?;
        let usage = read(&level.join("memory.current"))
            .map_err(|e| format!("cannot read memory.current ({e})"))
            .and_then(|text| {
                text.trim()
                    .parse::<u64>()
                    .map_err(|_| "invalid memory.current".into())
            });
        match usage {
            Ok(used) => Ok(Some(limit.saturating_sub(used))),
            Err(reason) => {
                // Even at zero usage this level cannot offer more than its hard cap.
                incomplete.get_or_insert(reason);
                Ok(Some(limit))
            }
        }
    }

    fn cgroup_headroom(
        membership: &str,
        read: impl Fn(&Path) -> std::io::Result<String>,
        warn: impl FnOnce(&str),
    ) -> Result<Option<u64>, String> {
        let path = membership
            .lines()
            .find_map(|line| line.strip_prefix("0::"))
            .ok_or("no unified cgroup entry")?;
        let relative = Path::new(path)
            .strip_prefix("/")
            .map_err(|_| "invalid cgroup path")?;
        if relative
            .components()
            .any(|part| !matches!(part, std::path::Component::Normal(_)))
        {
            return Err("cgroup path is outside the visible hierarchy".into());
        }
        let mut available: Option<u64> = None;
        let mut incomplete = None;
        for level in relative.ancestors() {
            match level_headroom(level, &read, &mut incomplete) {
                Ok(Some(free)) => available = Some(available.map_or(free, |prior| prior.min(free))),
                Ok(None) => {}
                Err(reason) => {
                    incomplete.get_or_insert(reason);
                }
            }
        }
        if let Some(reason) = incomplete {
            if available.is_none() {
                return Err(reason);
            }
            warn(&reason);
        }
        Ok(available.map(|bytes| bytes / (1024 * 1024)))
    }

    // Membership is relative to the caller's cgroup namespace. An inherited
    // mount can expose a different root (e.g. /.. after unshare).
    fn check_cgroup_mount(info: &str) -> Result<(), String> {
        let mut matches = info.lines().filter_map(|line| {
            let (mount, fs) = line.split_once(" - ")?;
            let mut fields = mount.split_ascii_whitespace();
            let root = fields.nth(3)?;
            let target = fields.next()?;
            (target == "/sys/fs/cgroup").then_some((root, fs.split_ascii_whitespace().next()?))
        });
        if matches.next() == Some(("/", "cgroup2")) && matches.next().is_none() {
            Ok(())
        } else {
            Err("cannot map the cgroup namespace to /sys/fs/cgroup".into())
        }
    }

    pub(super) fn cgroup_memory(warn: impl FnOnce(&str)) -> Result<Option<u64>, String> {
        let info = std::fs::read_to_string("/proc/self/mountinfo")
            .map_err(|e| format!("cannot read cgroup mount information ({e})"))?;
        check_cgroup_mount(&info)?;
        let root = Path::new("/sys/fs/cgroup");
        if !root.join("cgroup.controllers").is_file() {
            return Err("cannot inspect the cgroup v2 mount at /sys/fs/cgroup".into());
        }
        let membership = std::fs::read_to_string("/proc/self/cgroup")
            .map_err(|e| format!("cannot read cgroup membership ({e})"))?;
        cgroup_headroom(
            &membership,
            |file| std::fs::read_to_string(root.join(file)),
            warn,
        )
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
        fn checks_usage_at_every_visible_level() {
            let free = cgroup_headroom(
                "0::/slice/child\n",
                |path| {
                    let bytes: u64 = match path.to_str().unwrap() {
                        "slice/child/memory.max" => 3000,
                        "slice/child/memory.current" => 200,
                        "slice/memory.max" => 4000,
                        "slice/memory.current" => 3000,
                        "memory.max" => return Ok("max\n".into()),
                        other => panic!("unexpected read {other}"),
                    };
                    Ok((bytes * 1024 * 1024).to_string())
                },
                |_| panic!("unexpected warning"),
            )
            .unwrap();
            assert_eq!(free, Some(1000));
        }

        #[test]
        fn handles_root_limits_unbounded_and_over_limit_usage() {
            let free = cgroup_headroom(
                "0::/",
                |path| {
                    Ok(if path.ends_with("memory.max") {
                        "4096".into()
                    } else {
                        "4097".into()
                    })
                },
                |_| panic!("unexpected warning"),
            )
            .unwrap();
            assert_eq!(free, Some(0));
            assert_eq!(
                cgroup_headroom("0::/leaf", |_| Ok("max".into()), |_| panic!()).unwrap(),
                None
            );
            assert_eq!(
                cgroup_headroom(
                    "0::/",
                    |path| match path.to_str().unwrap() {
                        "cgroup.controllers" => Ok("cpu memory io".into()),
                        _ => Err(std::io::ErrorKind::NotFound.into()),
                    },
                    |_| panic!()
                )
                .unwrap(),
                None
            );
        }

        #[test]
        fn rejects_inherited_subtree_and_ambiguous_cgroup_mounts() {
            let valid = "35 27 0:33 / /sys/fs/cgroup rw shared:9 - cgroup2 cgroup2 rw";
            check_cgroup_mount(valid).unwrap();
            for root in ["/..", "/../..", "/tenant"] {
                let inherited = valid.replace(" / ", &format!(" {root} "));
                assert!(check_cgroup_mount(&inherited).is_err());
            }
            assert!(check_cgroup_mount(&valid.replace("cgroup2", "cgroup")).is_err());
            assert!(check_cgroup_mount(&format!("{valid}\n{valid}")).is_err());
            assert!(check_cgroup_mount("").is_err());
        }

        #[test]
        fn missing_root_memory_controller_is_unknown() {
            let result = cgroup_headroom(
                "0::/",
                |path| match path.to_str().unwrap() {
                    "cgroup.controllers" => Ok("cpu io".into()),
                    _ => Err(std::io::ErrorKind::NotFound.into()),
                },
                |_| panic!(),
            );
            assert!(result.unwrap_err().contains("controller unavailable"));
        }

        #[test]
        fn preserves_insufficient_budget_on_either_side_of_missing_counter() {
            for hidden in ["slice/leaf/memory.max", "slice/memory.current"] {
                let mut warned = false;
                let free = cgroup_headroom(
                    "0::/slice/leaf",
                    |path| match path.to_str().unwrap() {
                        name if name == hidden => Err(std::io::ErrorKind::NotFound.into()),
                        "memory.max" => Ok("max".into()),
                        name if name.ends_with("memory.max") => {
                            Ok((1024 * 1024 * 1024).to_string())
                        }
                        _ => Ok("0".into()),
                    },
                    |_| warned = true,
                )
                .unwrap()
                .unwrap();
                assert!(warned);
                assert_eq!(free, 1024);
                assert!(capacity(free, 2048).is_err());
            }
        }

        #[test]
        fn missing_or_invalid_usage_preserves_tighter_leaf_cap() {
            for missing in [false, true] {
                let mut warned = false;
                let upper = cgroup_headroom(
                    "0::/parent/leaf",
                    |path| match path.to_str().unwrap() {
                        "parent/leaf/memory.max" => Ok((512_u64 << 20).to_string()),
                        "parent/leaf/memory.current" if missing => {
                            Err(std::io::ErrorKind::NotFound.into())
                        }
                        "parent/leaf/memory.current" => Ok("invalid".into()),
                        "parent/memory.max" => Ok((4096_u64 << 20).to_string()),
                        "parent/memory.current" => Ok("0".into()),
                        "memory.max" => Ok("max".into()),
                        other => panic!("unexpected read {other}"),
                    },
                    |reason| warned = reason.contains("memory.current"),
                )
                .unwrap()
                .unwrap();
                assert!(warned);
                assert_eq!(upper, 512);
                assert!(capacity(upper, 384).is_err());
            }
        }

        #[test]
        fn refuses_hidden_paths_and_bad_counters() {
            for path in ["1:memory:/v1", "0::relative", "0::/../outside"] {
                assert!(
                    cgroup_headroom(path, |_| panic!("unexpected read"), |_| panic!()).is_err()
                );
            }
            assert!(cgroup_headroom("0::/a", |_| Ok("bogus".into()), |_| panic!()).is_err());
            assert!(cgroup_headroom(
                "0::/a",
                |_| Err(std::io::ErrorKind::NotFound.into()),
                |_| panic!()
            )
            .is_err());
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
