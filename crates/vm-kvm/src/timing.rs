//! Opt-in phase-timing instrumentation for the restore/fork hot path.
//!
//! Enabled by `NANOVM_TIMING=1`. When disabled (the default), every
//! method is a trivial no-op — there is no measurable overhead on
//! production runs. When enabled, emits one line per phase boundary
//! to `stderr`, plus a single `restore` end line with cumulative
//! elapsed time and faults / block-I/O deltas read from
//! `/proc/self/stat` and `/proc/self/io`.
//!
//! Line shape (grep-friendly, no tracing subscriber required):
//!
//! ```text
//! nanovm-timing: span=restore phase=runtime_restored t_us=382 cum_us=382
//! nanovm-timing: span=restore phase=vcpu_spawned t_us=12 cum_us=394
//! nanovm-timing: span=restore phase=reseed_done t_us=73120 cum_us=73514
//! nanovm-timing: span=restore phase=end total_us=73612 majflt_delta=4 minflt_delta=317 read_bytes_delta=524288 write_bytes_delta=0
//! ```
//!
//! `t_us` is the time since the previous `mark` (or the span start
//! for the first mark); `cum_us` is the time since the span started.
//!
//! `majflt_delta` and `minflt_delta` are process-wide major/minor
//! fault counts (`/proc/self/stat`), so they cover whichever thread
//! ran — in particular the vCPU thread's first-touch minor faults
//! on the CoW guest memory. `read_bytes_delta` / `write_bytes_delta`
//! are process-wide disk-I/O counters from `/proc/self/io` (zero is
//! a valid value when the page cache absorbed the read, so compare
//! across runs rather than reading it as absolute cost).
//!
//! The whole module is gated by `#[cfg(feature = "kvm")]` in
//! `lib.rs`: nothing here compiles without `/dev/kvm` support, so
//! there is no need for a stub implementation.

use std::sync::OnceLock;
use std::time::Instant;

pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| matches!(std::env::var("NANOVM_TIMING").as_deref(), Ok("1")))
}

#[derive(Clone, Copy, Default)]
struct FaultCounters {
    minflt: u64,
    majflt: u64,
}

/// Read `(minflt, majflt)` from `/proc/self/stat`. Returns zeros on
/// any error — this is diagnostic-only, a transient read failure
/// must not contaminate the hot path.
fn fault_counters() -> FaultCounters {
    let Ok(s) = std::fs::read_to_string("/proc/self/stat") else {
        return FaultCounters::default();
    };
    // /proc/<pid>/stat: fields separated by spaces, but the second
    // field (comm) can contain spaces and parens. Skip up to the
    // trailing ')' and split the rest on whitespace. Per proc(5),
    // tokens after `)` start at state (0-based position 0), so
    // minflt is at position 7 and majflt at position 9:
    // state ppid pgrp session tty_nr tpgid flags minflt cminflt
    // majflt ...
    let Some(rest) = s.rsplit_once(')').map(|(_, rest)| rest.trim_start()) else {
        return FaultCounters::default();
    };
    let mut it = rest.split_whitespace();
    let minflt = it.nth(7).and_then(|f| f.parse().ok()).unwrap_or(0);
    // After .nth(7) the iterator points past position 7, so skipping
    // one (position 8 = cminflt) lands on position 9 = majflt.
    let majflt = it.nth(1).and_then(|f| f.parse().ok()).unwrap_or(0);
    FaultCounters { minflt, majflt }
}

#[derive(Clone, Copy, Default)]
struct IoCounters {
    read_bytes: u64,
    write_bytes: u64,
}

/// Read `read_bytes` / `write_bytes` from `/proc/self/io`. Returns
/// zeros on any error — diagnostic-only.
fn io_counters() -> IoCounters {
    let Ok(s) = std::fs::read_to_string("/proc/self/io") else {
        return IoCounters::default();
    };
    let mut out = IoCounters::default();
    for line in s.lines() {
        if let Some(v) = line.strip_prefix("read_bytes: ") {
            out.read_bytes = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("write_bytes: ") {
            out.write_bytes = v.trim().parse().unwrap_or(0);
        }
    }
    out
}

/// Opt-in phase timer. `start` captures `Instant::now()` and the
/// baseline fault / block-I/O counters; `mark` emits a delta line
/// and advances the cursor; `finish` emits the end line. When
/// `NANOVM_TIMING` is not set, every method is a no-op.
pub(crate) struct Timing {
    span: &'static str,
    inner: Option<TimingInner>,
}

struct TimingInner {
    start: Instant,
    last: Instant,
    faults_start: FaultCounters,
    io_start: IoCounters,
}

impl Timing {
    pub(crate) fn start(span: &'static str) -> Self {
        if !enabled() {
            return Self { span, inner: None };
        }
        let now = Instant::now();
        Self {
            span,
            inner: Some(TimingInner {
                start: now,
                last: now,
                faults_start: fault_counters(),
                io_start: io_counters(),
            }),
        }
    }

    pub(crate) fn mark(&mut self, phase: &'static str) {
        let Some(inner) = self.inner.as_mut() else {
            return;
        };
        let now = Instant::now();
        let t_us = now.duration_since(inner.last).as_micros();
        let cum_us = now.duration_since(inner.start).as_micros();
        eprintln!(
            "nanovm-timing: span={} phase={} t_us={} cum_us={}",
            self.span, phase, t_us, cum_us,
        );
        inner.last = now;
    }

    pub(crate) fn finish(self) {
        let Some(inner) = self.inner else { return };
        let now = Instant::now();
        let total_us = now.duration_since(inner.start).as_micros();
        let faults_end = fault_counters();
        let io_end = io_counters();
        let majflt_delta = faults_end.majflt.saturating_sub(inner.faults_start.majflt);
        let minflt_delta = faults_end.minflt.saturating_sub(inner.faults_start.minflt);
        let read_bytes_delta = io_end.read_bytes.saturating_sub(inner.io_start.read_bytes);
        let write_bytes_delta = io_end
            .write_bytes
            .saturating_sub(inner.io_start.write_bytes);
        eprintln!(
            "nanovm-timing: span={} phase=end total_us={} majflt_delta={} \
             minflt_delta={} read_bytes_delta={} write_bytes_delta={}",
            self.span, total_us, majflt_delta, minflt_delta, read_bytes_delta, write_bytes_delta,
        );
    }
}
