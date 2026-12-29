//! Compare complete, independent batches at observed case counts only.
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::num::{NonZeroU32, NonZeroU64};
use std::path::Path;
use std::process::ExitCode;

// Serde's derived struct visitor also accepts positional arrays. Require
// named fields without buffering a second JSON tree or losing duplicate keys.
fn object<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Named<T>(std::marker::PhantomData<T>);

    impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Named<T> {
        type Value = T;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a JSON object")
        }

        fn visit_map<M: serde::de::MapAccess<'de>>(self, map: M) -> Result<T, M::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }

    deserializer.deserialize_map(Named(std::marker::PhantomData))
}

#[derive(Debug, Deserialize)]
#[serde(transparent, bound(deserialize = "T: Deserialize<'de>"))]
struct Object<T>(#[serde(deserialize_with = "object")] T);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    workload: String,
    baseline: String,
    trials: Vec<Object<Pair>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair {
    verified: bool,
    #[serde(deserialize_with = "object")]
    baseline: Batch,
    #[serde(deserialize_with = "object")]
    snapshot: Batch,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    setup_us: u64,
    cases_us: Vec<u64>,
    cleanup_us: u64,
}

impl Batch {
    fn total(&self) -> Result<u64, String> {
        if self.cases_us.is_empty() || self.cases_us.contains(&0) {
            return Err("each batch needs positive case durations".into());
        }
        self.cases_us
            .iter()
            .chain([&self.cleanup_us])
            .try_fold(self.setup_us, |sum, &value| sum.checked_add(value))
            .ok_or_else(|| "batch duration overflow".into())
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
pub(super) struct RunnerRate {
    pub micros_per_hour: NonZeroU64,
    pub billing_seconds: Option<NonZeroU32>,
}

#[derive(Debug, Serialize)]
struct Estimate {
    baseline_micros: u64,
    snapshot_micros: u64,
    saved_micros: i128,
}

impl RunnerRate {
    fn cost(self, duration_us: u64) -> Result<u64, String> {
        const HOUR_US: u128 = 3_600_000_000;
        let billed_us = match self.billing_seconds {
            Some(seconds) => {
                let step = u64::from(seconds.get()) * 1_000_000;
                duration_us
                    .div_ceil(step)
                    .checked_mul(step)
                    .ok_or("rounded batch duration overflow")?
            }
            None => duration_us,
        };
        // Multiply before rounding. Two u64 factors plus half an hour fit u128.
        let scaled = u128::from(billed_us) * u128::from(self.micros_per_hour.get());
        u64::try_from((scaled + HOUR_US / 2) / HOUR_US)
            .map_err(|_| "estimated runner cost overflow".into())
    }

    fn estimate(self, row: &Comparison) -> Result<Estimate, String> {
        let baseline_micros = self.cost(row.baseline_total_us)?;
        let snapshot_micros = self.cost(row.snapshot_total_us)?;
        Ok(Estimate {
            baseline_micros,
            snapshot_micros,
            saved_micros: i128::from(baseline_micros) - i128::from(snapshot_micros),
        })
    }
}

#[derive(Debug, Serialize)]
struct Comparison {
    cases: usize,
    baseline_total_us: u64,
    snapshot_total_us: u64,
    snapshot_first_case_us: u64,
    saved_us: i128,
    #[serde(skip_serializing_if = "Option::is_none")]
    estimated_runner_cost: Option<Estimate>,
}

#[derive(Debug, Serialize)]
struct Report {
    workload: String,
    baseline: String,
    first_break_even_cases: Option<usize>,
    break_even_through_last_tested_cases: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    runner_rate: Option<RunnerRate>,
    comparisons: Vec<Comparison>,
}

fn compare(evidence: Evidence) -> Result<Report, String> {
    if evidence.workload.trim().is_empty()
        || evidence.baseline.trim().is_empty()
        || evidence.trials.is_empty()
    {
        return Err("supply a workload, baseline name and at least one paired trial".into());
    }
    let mut report = Report {
        workload: evidence.workload,
        baseline: evidence.baseline,
        first_break_even_cases: None,
        break_even_through_last_tested_cases: None,
        runner_rate: None,
        comparisons: Vec::new(),
    };
    let mut previous = 0;
    for (index, Object(pair)) in evidence.trials.into_iter().enumerate() {
        let cases = pair.baseline.cases_us.len();
        if !pair.verified {
            return Err(format!(
                "trial {} is unverified: confirm equivalent application, isolation and cleanup checks for both batches",
                index + 1
            ));
        }
        let trial = index + 1;
        let snapshot_cases = pair.snapshot.cases_us.len();
        if cases == 0 || snapshot_cases == 0 {
            return Err(format!(
                "trial {trial} has an empty batch: supply cases_us for both batches"
            ));
        }
        if cases != snapshot_cases {
            return Err(format!("trial {trial} has mismatched batch sizes: baseline {cases}, snapshot {snapshot_cases}"));
        }
        if cases <= previous {
            return Err(format!(
                "trial {trial} case count {cases} must exceed previous count {previous}"
            ));
        }
        let baseline_total_us = pair
            .baseline
            .total()
            .map_err(|e| format!("trial {} baseline: {e}", index + 1))?;
        let snapshot_total_us = pair
            .snapshot
            .total()
            .map_err(|e| format!("trial {} snapshot: {e}", index + 1))?;
        let saved_us = i128::from(baseline_total_us) - i128::from(snapshot_total_us);
        if saved_us >= 0 {
            report.first_break_even_cases.get_or_insert(cases);
            report
                .break_even_through_last_tested_cases
                .get_or_insert(cases);
        } else {
            report.break_even_through_last_tested_cases = None;
        }
        report.comparisons.push(Comparison {
            cases,
            baseline_total_us,
            snapshot_total_us,
            snapshot_first_case_us: pair.snapshot.cases_us[0],
            saved_us,
            estimated_runner_cost: None,
        });
        previous = cases;
    }
    Ok(report)
}

fn analyze(path: &Path, rate: Option<RunnerRate>) -> Result<String, String> {
    const LIMIT: u64 = 4 * 1024 * 1024;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Opening a FIFO can hang before we can inspect the opened descriptor.
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY);
    }
    let file = options.open(path).map_err(|e| e.to_string())?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("expected a regular JSON evidence file".into());
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > LIMIT {
        return Err("input exceeds 4 MiB".into());
    }
    let Object(evidence) = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let mut report = compare(evidence)?;
    if let Some(rate) = rate {
        report.runner_rate = Some(rate);
        for row in &mut report.comparisons {
            row.estimated_runner_cost = Some(rate.estimate(row)?);
        }
    }
    serde_json::to_string_pretty(&report).map_err(|e| e.to_string())
}

fn write_report(mut output: impl Write, report: &str) -> io::Result<()> {
    writeln!(output, "{report}")?;
    output.flush()
}

pub(super) fn run(path: &Path, rate: Option<RunnerRate>) -> ExitCode {
    match analyze(path, rate).and_then(|report| {
        write_report(io::stdout().lock(), &report)
            .map_err(|err| format!("cannot write report: {err}"))
    }) {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            let _ = writeln!(io::stderr().lock(), "nanovm analyze: {reason}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_propagates_write_and_flush_errors() {
        struct FailsOnFlush;
        impl Write for FailsOnFlush {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                Ok(data.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
        }
        assert_eq!(
            write_report(&mut [0u8; 1][..], "{}").unwrap_err().kind(),
            io::ErrorKind::WriteZero
        );
        assert_eq!(
            write_report(FailsOnFlush, "{}").unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        let mut out = Vec::new();
        write_report(&mut out, "{}").unwrap();
        assert_eq!(out, b"{}\n");
    }

    fn trial(n: usize, setup: u64) -> Pair {
        Pair {
            verified: true,
            baseline: Batch {
                setup_us: 1,
                cases_us: vec![10; n],
                cleanup_us: 1,
            },
            snapshot: Batch {
                setup_us: setup,
                cases_us: vec![2; n],
                cleanup_us: 2,
            },
        }
    }
    fn evidence(trials: Vec<Pair>) -> Evidence {
        Evidence {
            workload: "fixture".into(),
            baseline: "cold".into(),
            trials: trials.into_iter().map(Object).collect(),
        }
    }

    #[test]
    fn charges_setup_and_cleanup_and_keeps_first_case() {
        let mut t = trial(1, 8);
        t.snapshot.cases_us[0] = 7;
        let report = compare(evidence(vec![t, trial(2, 16)])).unwrap();
        assert_eq!(report.comparisons[0].saved_us, -5);
        assert_eq!(report.comparisons[0].snapshot_first_case_us, 7);
        assert_eq!(report.comparisons[1].saved_us, 0);
        assert_eq!(report.first_break_even_cases, Some(2));
    }

    #[test]
    fn reports_reversals_without_inventing_untested_points() {
        let report = compare(evidence(vec![trial(1, 1), trial(4, 40), trial(7, 20)])).unwrap();
        assert_eq!(report.first_break_even_cases, Some(1));
        assert_eq!(report.break_even_through_last_tested_cases, Some(7));
        let report = compare(evidence(vec![trial(2, 100)])).unwrap();
        assert_eq!(report.first_break_even_cases, None);
        assert_eq!(report.break_even_through_last_tested_cases, None);
    }

    #[test]
    fn refuses_incomplete_unverified_mismatched_and_overflowing_measurements() {
        let mut failed = trial(1, 1);
        failed.verified = false;
        let mut mismatch = trial(1, 1);
        mismatch.snapshot.cases_us.push(2);
        let mut zero = trial(1, 1);
        zero.baseline.cases_us[0] = 0;
        for pairs in [
            vec![],
            vec![failed],
            vec![mismatch],
            vec![zero],
            vec![trial(1, u64::MAX)],
            vec![trial(2, 0), trial(1, 1)],
        ] {
            assert!(compare(evidence(pairs)).is_err());
        }
    }

    #[test]
    fn price_rounds_once_per_batch_and_preserves_negative_savings() {
        let rate = RunnerRate {
            micros_per_hour: NonZeroU64::new(3_600_000).unwrap(),
            billing_seconds: NonZeroU32::new(60),
        };
        let mut pair = trial(1, 60_000_000);
        pair.baseline.cases_us[0] = 59_999_998;
        let report = compare(evidence(vec![pair])).unwrap();
        let estimate = rate.estimate(&report.comparisons[0]).unwrap();
        assert_eq!(estimate.baseline_micros, 60_000);
        assert_eq!(estimate.snapshot_micros, 120_000);
        assert_eq!(estimate.saved_micros, -60_000);
        assert!(rate.cost(u64::MAX).is_err());
    }

    #[test]
    fn faster_jobs_can_cost_the_same_after_rounding() {
        let rate = RunnerRate {
            micros_per_hour: NonZeroU64::new(3_600_000).unwrap(),
            billing_seconds: NonZeroU32::new(60),
        };
        let report = compare(evidence(vec![trial(4, 10)])).unwrap();
        let row = &report.comparisons[0];
        assert!(row.saved_us > 0);
        assert_eq!(rate.estimate(row).unwrap().saved_micros, 0);
        let timing_only = serde_json::to_value(&report).unwrap();
        assert!(timing_only.get("runner_rate").is_none());
        assert!(timing_only["comparisons"][0]
            .get("estimated_runner_cost")
            .is_none());
    }

    #[test]
    fn exact_duration_rounds_half_up_without_floating_point() {
        let rate = RunnerRate {
            micros_per_hour: NonZeroU64::new(3_600_000).unwrap(),
            billing_seconds: None,
        };
        assert_eq!(rate.cost(499).unwrap(), 0);
        assert_eq!(rate.cost(500).unwrap(), 1);
        assert_eq!(rate.cost(3_600_000_000).unwrap(), 3_600_000);
        let expensive = RunnerRate {
            micros_per_hour: NonZeroU64::MAX,
            ..rate
        };
        assert!(expensive.cost(u64::MAX).is_err());
    }
}
