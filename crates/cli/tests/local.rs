#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::process::Command;

#[test]
fn local_passes_flags_to_the_packaged_controller() {
    let dir = tempfile::tempdir().unwrap();
    let cli = dir.path().join("nanovm");
    std::fs::copy(env!("CARGO_BIN_EXE_nanovm"), &cli).unwrap();
    let missing = Command::new(&cli)
        .current_dir(dir.path())
        .args(["local", "run"])
        .output()
        .unwrap();
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("complete Linux"));
    std::fs::create_dir(dir.path().join("local")).unwrap();
    std::fs::write(
        dir.path().join("local/session.py"),
        "import sys, os\nassert sys.flags.isolated and 'NANOVM_TOKEN' not in os.environ\nprint(*sys.argv[1:])\n",
    )
    .unwrap();
    let outside = Command::new(&cli)
        .args(["local", "run"])
        .current_dir(dir.path().join("local"))
        .output()
        .unwrap();
    assert!(!outside.status.success());
    for args in [vec!["--help"], vec!["run", "--workers", "2"]] {
        let output = Command::new(&cli)
            .current_dir(dir.path())
            .env("NANOVM_TOKEN", "private")
            .arg("local")
            .args(&args)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            args.join(" ")
        );
    }
}
