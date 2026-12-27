//! Opt-in phase-timing instrumentation for the restore/fork hot path.
//!
//! Enabled by `NANOVM_TIMING=1`. When disabled (the default), every
//! method is a trivial no-op — there is no measurable overhead on
//! production runs. When enabled, emits one line per phase boundary
//! to `stderr`, plus a single `restore` end line with cumulative
//! elapsed time and a `MajFlt` delta read from `/proc/self/stat`.
//!
//! Line shape (grep-friendly, no tracing subscriber required):
//!
//! ```text
//! nanovm-timing: span=restore phase=runtime_restored t_us=382 cum_us=382
//! nanovm-timing: span=restore phase=vcpu_spawned t_us=12 cum_us=394
//! nanovm-timing: span=restore phase=reseed_done t_us=73120 cum_us=73514
//! nanovm-timing: span=restore phase=end total_us=73612 majflt_delta=4
//! ```
//!
//! `t_us` is the time since the previous `mark` (or the span start
//! for the first mark); `cum_us` is the time since the span started.
//!
//! The whole module is gated by `#[cfg(feature = "kvm")]` in
//! `lib.rs`: nothing here compiles without `/dev/kvm` support, so
//! there is no need for a stub implementation.

use std::sync::OnceLock;
use std::time::Instant;

fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| matches!(std::env::var("NANOVM_TIMING").as_deref(), Ok("1")))
}

/// Read `MajFlt` from `/proc/self/stat`. Returns 0 on any error —
/// this is diagnostic-only, a transient read failure must not
/// contaminate the hot path.
fn majflt() -> u64 {
    let Ok(s) = std::fs::read_to_string("/proc/self/stat") else {
        return 0;
    };
    // /proc/<pid>/stat: fields separated by spaces, but the second
    // field (comm) can contain spaces and parens. Skip up to the
    // trailing ')' and split the rest on whitespace. Per proc(5),
    // the tokens after `)` start at state (position 0), so MajFlt —
    // the 12th field in the 1-indexed proc(5) listing, after pid,
    // comm, state, ppid, pgrp, session, tty_nr, tpgid, flags,
    // minflt, cminflt — is at position 9.
    let Some(rest) = s.rsplit_once(')').map(|(_, rest)| rest.trim_start()) else {
        return 0;
    };
    rest.split_whitespace()
        .nth(9)
        .and_then(|f| f.parse().ok())
        .unwrap_or(0)
}

/// Opt-in phase timer. `start` captures `Instant::now()` and the
/// baseline `MajFlt`; `mark` emits a delta line and advances the
/// cursor; `finish` emits the end line. When `NANOVM_TIMING` is not
/// set, every method is a no-op.
pub(crate) struct Timing {
    span: &'static str,
    inner: Option<TimingInner>,
}

struct TimingInner {
    start: Instant,
    last: Instant,
    majflt_start: u64,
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
                majflt_start: majflt(),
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
        let majflt_delta = majflt().saturating_sub(inner.majflt_start);
        eprintln!(
            "nanovm-timing: span={} phase=end total_us={} majflt_delta={}",
            self.span, total_us, majflt_delta,
        );
    }
}
