//! Exercise the same local-only entry point and example as a user.
#![cfg(target_os = "linux")]

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn analyze(input: &Path) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_nanovm"))
        .arg("analyze")
        .arg(input)
        .env_remove("NANOVM_TOKEN")
        .env("NANOVM_SERVER", "http://127.0.0.1:1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            child.wait().unwrap();
            panic!("local analysis did not terminate");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child.wait_with_output().unwrap()
}

#[test]
fn rejects_named_fifo_without_a_writer() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("no-writer");
    assert!(Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());
    let out = analyze(&fifo);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("expected a regular JSON evidence file"));
}

#[test]
fn documented_batches_are_charged_in_full_and_unverified_pairs_fail() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("trials.json");
    let example = example();
    std::fs::write(&input, example).unwrap();
    let out = analyze(&input);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["first_break_even_cases"], 2);
    assert_eq!(report["comparisons"][0]["saved_us"], -65);
    assert_eq!(report["comparisons"][1]["saved_us"], 10);

    let mut data: serde_json::Value = serde_json::from_str(example).unwrap();
    data["trials"][1]["verified"] = false.into();
    std::fs::write(&input, data.to_string()).unwrap();
    let out = analyze(&input);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
}

fn example() -> &'static str {
    include_str!("../../../docs/analyze.md")
        .split_once("```json\n")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0
}

#[test]
fn file_size_boundary_includes_trailing_whitespace() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("boundary.json");
    let mut bytes = example().as_bytes().to_vec();
    bytes.resize(4 * 1024 * 1024, b' ');
    std::fs::write(&input, &bytes).unwrap();
    let ok = analyze(&input);
    assert!(ok.status.success());
    let report: serde_json::Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(report["first_break_even_cases"], 2);
    bytes.push(b' ');
    std::fs::write(&input, &bytes).unwrap();
    let over = analyze(&input);
    assert_eq!(over.status.code(), Some(1));
    assert!(over.stdout.is_empty());
    assert!(String::from_utf8_lossy(&over.stderr).contains("exceeds 4 MiB"));
}

#[test]
fn identifies_the_bad_trial_and_batch_even_when_earlier_pairs_pass() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("invalid.json");
    for (batch, micros) in [("baseline", 0), ("snapshot", u64::MAX)] {
        let mut data: serde_json::Value = serde_json::from_str(example()).unwrap();
        data["trials"][1][batch]["cases_us"][0] = micros.into();
        std::fs::write(&input, data.to_string()).unwrap();
        let out = analyze(&input);
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains(&format!("trial 2 {batch}")));
    }
}
