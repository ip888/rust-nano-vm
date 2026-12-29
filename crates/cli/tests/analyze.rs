//! Exercise the same local-only entry point and example as a user.
#![cfg(target_os = "linux")]

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn analyze(input: &Path) -> Output {
    analyze_with(input, &[])
}

fn analyze_with(input: &Path, options: &[&str]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_nanovm"))
        .arg("analyze")
        .arg(input)
        .args(options)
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
fn pricing_flags_report_signed_costs_without_changing_time_break_even() {
    use serde_json::{json, Value};

    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("priced.json");
    let mut data: Value = serde_json::from_str(example()).unwrap();
    // Push a different batch just over one billing minute in each trial.
    data["trials"][0]["snapshot"]["setup_us"] = json!(60_000_000);
    data["trials"][1]["baseline"]["setup_us"] = json!(60_000_000);
    std::fs::write(&input, data.to_string()).unwrap();

    let out = analyze_with(
        &input,
        &[
            "--runner-micros-per-hour",
            "3600000",
            "--billing-seconds",
            "60",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        report.as_object_mut().unwrap().remove("runner_rate"),
        Some(json!({"micros_per_hour": 3_600_000, "billing_seconds": 60}))
    );
    for (i, baseline, snapshot, saved) in [
        (0usize, 60_000, 120_000, -60_000),
        (1, 120_000, 60_000, 60_000),
    ] {
        let row = report["comparisons"][i].as_object_mut().unwrap();
        assert_eq!(
            row.remove("estimated_runner_cost"),
            Some(json!({
                "baseline_micros": baseline,
                "snapshot_micros": snapshot,
                "saved_micros": saved,
            }))
        );
    }
    assert_eq!(report["first_break_even_cases"], 2);
    assert_eq!(report["break_even_through_last_tested_cases"], 2);
    let plain = analyze(&input);
    assert!(plain.status.success());
    assert_eq!(
        report,
        serde_json::from_slice::<Value>(&plain.stdout).unwrap()
    );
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

// In a source checkout, a missing guide or stale fixture must fail. A
// packaged crate can sit inside an unrelated Cargo project's vendor tree.
fn documented_input(manifest: &Path) -> String {
    let fixture = example().replace("\r\n", "\n");
    if !manifest.ends_with("crates/cli") || manifest.join(".cargo_vcs_info.json").is_file() {
        return fixture;
    }
    let guide = std::fs::read_to_string(manifest.join("../../docs/analyze.md"))
        .expect("read the workspace guide")
        .replace("\r\n", "\n");
    let (_, block) = guide.split_once("```json\n").expect("example in guide");
    let (json, _) = block.split_once("```").expect("end of example");
    assert_eq!(json, fixture, "update the packaged test fixture");
    json.to_owned()
}

#[test]
fn distinguishes_vendored_crates_and_normalizes_windows_line_endings() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
    let vendor = root.join("vendor/cli");
    std::fs::create_dir_all(&vendor).unwrap();
    let fixture = documented_input(&vendor);
    let local = root.join("crates/cli");
    std::fs::create_dir_all(&local).unwrap();
    std::fs::create_dir(root.join("docs")).unwrap();
    let crlf = format!("```json\n{fixture}```\n").replace('\n', "\r\n");
    std::fs::write(root.join("docs/analyze.md"), crlf).unwrap();
    assert_eq!(documented_input(&local), fixture);
}

#[test]
fn documented_batches_are_charged_in_full_and_unverified_pairs_fail() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("trials.json");
    let example = documented_input(Path::new(env!("CARGO_MANIFEST_DIR")));
    std::fs::write(&input, &example).unwrap();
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

    let mut data: serde_json::Value = serde_json::from_str(&example).unwrap();
    data["trials"][1]["verified"] = false.into();
    std::fs::write(&input, data.to_string()).unwrap();
    let out = analyze(&input);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(error.contains("trial 2 is unverified"));
    assert!(error.contains("application, isolation and cleanup"));
}

#[test]
fn names_the_specific_case_count_problem() {
    use serde_json::{json, Value};
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("counts.json");
    for (baseline, snapshot, reason) in [
        (json!([]), json!([]), "empty batch"),
        (json!([1]), json!([1, 2]), "mismatched batch sizes"),
        (json!([1]), json!([2]), "must exceed previous count"),
    ] {
        let mut data: Value = serde_json::from_str(example()).unwrap();
        data["trials"][1]["baseline"]["cases_us"] = baseline;
        data["trials"][1]["snapshot"]["cases_us"] = snapshot;
        std::fs::write(&input, data.to_string()).unwrap();
        let out = analyze(&input);
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        let message = String::from_utf8_lossy(&out.stderr);
        assert!(
            message.contains("trial 2") && message.contains(reason),
            "{message}"
        );
    }
}

fn example() -> &'static str {
    include_str!("trials.json")
}

#[test]
fn rejects_positional_arrays_in_place_of_named_fields() {
    use serde_json::{json, Value};

    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("positional.json");
    let original: Value = serde_json::from_str(example()).unwrap();
    for (path, replacement) in [
        ("", json!(["workload", "cold", original["trials"]])),
        (
            "/trials/0",
            json!([
                true,
                original["trials"][0]["baseline"],
                original["trials"][0]["snapshot"]
            ]),
        ),
        ("/trials/0/baseline", json!([0, [100], 0])),
        ("/trials/0/snapshot", json!([120, [40], 5])),
    ] {
        let mut malformed = original.clone();
        *malformed.pointer_mut(path).unwrap() = replacement;
        std::fs::write(&input, malformed.to_string()).unwrap();
        let out = analyze(&input);
        assert_eq!(out.status.code(), Some(1), "{path}");
        assert!(out.stdout.is_empty());
    }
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
