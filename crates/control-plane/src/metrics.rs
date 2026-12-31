//! Prometheus exposition for the fork data plane.
//!
//! Hand-rolled to avoid pulling in the `prometheus` crate (~15 transitive
//! deps for what amounts to two counters and a sum/count pair). The text
//! format is stable since 2014 and the renderer here implements it
//! exactly.
//!
//! Exposed series:
//!
//! - `nanovm_forks_total{token="tok-…"}` — successful `POST
//!   /v1/snapshots/:id/fork` calls, labeled by token fingerprint
//!   (`tok-<first4>-<len>`; the raw bearer never leaves the request).
//! - `nanovm_fork_quota_throttled_total{token="…"}` — `/fork` attempts
//!   rejected by the per-token quota with `429`.
//! - `nanovm_fork_latency_ms_sum` / `nanovm_fork_latency_ms_count` —
//!   sum + count of fork wall-time in milliseconds (rate gives mean
//!   latency: `rate(sum) / rate(count)`).
//! - `nanovm_fork_latency_ms_bucket{le="…"}` — Prometheus histogram
//!   buckets at 1, 2, 5, 10, 20, 50, 100, 200, 500, 1000 ms, plus
//!   `+Inf`, suitable for `histogram_quantile(0.95, …)`. Companion
//!   to the sum/count pair; the three together are the full
//!   histogram the Prometheus text format defines.
//! - `nanovm_cold_fork_latency_ms_bucket{le="…"}` / `_sum` / `_count`
//!   — the subset of the previous histogram restricted to cold-path
//!   forks (those that fell through the warm pool to a real snapshot
//!   restore). Lets Stage 9A alert on cold-start p95 ≤ 50 ms without
//!   warm pops biasing the quantile toward zero.
//! - `nanovm_fork_attempts_total{status="2xx"|"4xx"|"5xx"}` — every
//!   `/fork` request classified by HTTP status class, so the
//!   fork-success SLO can divide exactly rather than inferring the
//!   denominator from (success + throttle + dunning). 5xx is a
//!   known gap today — only paths that reach the metrics layer bump
//!   the counter, so pre-handler panics / middleware aborts are not
//!   yet counted.
//! - `nanovm_warm_pool_hits_total` / `nanovm_warm_pool_misses_total` —
//!   `/fork` calls served from the pre-warmed pool vs. ones that fell
//!   through to a cold restore. Hit-rate is the warm-pool's headline
//!   number; misses are normal during cold-start or right after a
//!   burst that drains the queue.
//! - `nanovm_up 1` — heartbeat gauge so a stale process is detectable.
//!
//! Labels are deliberately limited to the token fingerprint. Per-route
//! / per-status labels would explode cardinality on user-controlled
//! inputs; if we add them later they should be on a separate name with
//! bounded cardinality.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// Upper bounds (inclusive) for fork-latency histogram buckets, in
/// milliseconds. Standard Prometheus-style decade-and-change ladder:
/// sub-millisecond bucket for warm-pool pops is implicit (the 1 ms
/// bucket captures them), then dense coverage through the 50 ms
/// cold-restore floor and out to a second for pathological
/// IO-pressure cases. `+Inf` is reported as a trailing bucket at
/// render time, never stored.
const FORK_LATENCY_BUCKETS_MS: &[u64] = &[1, 2, 5, 10, 20, 50, 100, 200, 500, 1000];

/// Escape a string for use as a Prometheus label *value*. Spec requires
/// escaping `\`, `"`, and `\n`. We also escape `\r` defensively so a
/// stray carriage return can't corrupt the exposition. Order matters:
/// escape `\\` first so the new `\` characters introduced by the other
/// substitutions aren't doubled. Returns `Cow::Borrowed` on the common
/// path so the hot loop allocates nothing for well-formed inputs.
fn escape_label(v: &str) -> std::borrow::Cow<'_, str> {
    if v.bytes().any(|b| matches!(b, b'\\' | b'"' | b'\n' | b'\r')) {
        std::borrow::Cow::Owned(
            v.replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', "\\n")
                .replace('\r', "\\r"),
        )
    } else {
        std::borrow::Cow::Borrowed(v)
    }
}

/// Count and latency for the same set of successful fork requests.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct ForkUsage {
    pub(crate) count: u64,
    pub(crate) total_ms: u64,
}

impl ForkUsage {
    pub(crate) fn record(&mut self, latency_ms: u64) {
        self.count = self.count.saturating_add(1);
        self.total_ms = self.total_ms.saturating_add(latency_ms);
    }
}

/// Process-local metrics, shared via `Arc<Metrics>` in `AppState`.
#[derive(Debug)]
pub struct Metrics {
    /// Successful fork count, keyed by token fingerprint.
    forks_total: Mutex<HashMap<String, u64>>,
    /// Keep the two per-organization values under one lock so a concurrent
    /// report cannot pair a new count with an old latency sum or vice versa.
    forks_by_org: Mutex<HashMap<String, ForkUsage>>,
    /// Fork attempts rejected by the per-token quota (429).
    throttled_total: Mutex<HashMap<String, u64>>,
    /// Fork attempts rejected by the per-token quota (429), keyed by
    /// org id. Useful for the noisy-neighbor dashboard.
    throttled_total_by_org: Mutex<HashMap<String, u64>>,
    /// Sum of fork wall-time in milliseconds.
    fork_latency_ms_sum: AtomicU64,
    /// Number of latency observations recorded. Also serves as the
    /// `+Inf` bucket count for the histogram (every observation lands
    /// in `+Inf`, by definition of a cumulative Prometheus histogram).
    fork_latency_ms_count: AtomicU64,
    /// Cumulative bucket counts for the fork-latency histogram. Index
    /// `i` holds the count of observations with `latency_ms ≤
    /// FORK_LATENCY_BUCKETS_MS[i]`. Bucket boundaries are the
    /// Prometheus-standard decade-and-change ladder that works both
    /// for sub-millisecond warm-pool pops and tens-of-ms cold restores.
    fork_latency_ms_bucket: [AtomicU64; FORK_LATENCY_BUCKETS_MS.len()],
    /// Cold-path histogram: observations from forks that missed the
    /// warm pool and paid the full snapshot restore. Separate ladder
    /// so operators can SLO the cold-start claim without warm-pool
    /// hits biasing the quantile.
    cold_fork_latency_ms_sum: AtomicU64,
    cold_fork_latency_ms_count: AtomicU64,
    cold_fork_latency_ms_bucket: [AtomicU64; FORK_LATENCY_BUCKETS_MS.len()],
    /// Classified fork-attempt counter. Labels are HTTP status classes
    /// ("2xx", "4xx", "5xx"); cardinality is bounded by the filter in
    /// `record_fork_attempt`.
    fork_attempts_total: Mutex<HashMap<String, u64>>,
    /// `/fork` calls served from the warm pool.
    warm_pool_hits: AtomicU64,
    /// `/fork` calls that fell through to a cold restore.
    warm_pool_misses: AtomicU64,
    /// Stripe webhook events observed, keyed by Stripe's `type` string
    /// (e.g. `invoice.paid`, `customer.subscription.updated`).
    /// Cardinality is bounded by Stripe's own event-type enum, so this
    /// is safe to label-by-value.
    stripe_events_total: Mutex<HashMap<String, u64>>,
    /// Fork attempts denied by dunning enforcement (402), keyed by
    /// `(org, status)`. Tuple key rather than a joined `"{org}|{status}"`
    /// string because [`crate::auth::OrgId`] is a plain UTF-8 `String`
    /// wrapper that accepts arbitrary characters — a `|` in the org id
    /// would corrupt the label split. Cardinality is bounded — Stripe's
    /// status enum is small and orgs are bounded by tenant count.
    /// Useful for the "how many customers am I actually gating?"
    /// dashboard tile.
    dunning_blocked_total: Mutex<HashMap<(String, String), u64>>,
    /// Guest-originated TX bytes (host-side measurement), keyed by
    /// org id. The sandbox's virtio-net backend feeds a
    /// [`vm_core::NetworkUsageCounters`]; the lifecycle hook drains
    /// the per-sandbox delta and adds it here before the sandbox is
    /// reaped. Series: `nanovm_network_tx_bytes_total_by_org`.
    network_tx_bytes_total_by_org: Mutex<HashMap<String, u64>>,
    /// Guest-delivered RX bytes, keyed by org id. Same lifecycle as
    /// TX. Series: `nanovm_network_rx_bytes_total_by_org`.
    network_rx_bytes_total_by_org: Mutex<HashMap<String, u64>>,
    /// Egress-gate refusals (connect attempts the policy denied),
    /// keyed by org id. Same lifecycle as TX/RX. Series:
    /// `nanovm_network_blocked_connections_total_by_org`.
    network_blocked_connections_total_by_org: Mutex<HashMap<String, u64>>,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            forks_total: Mutex::default(),
            forks_by_org: Mutex::default(),
            throttled_total: Mutex::default(),
            throttled_total_by_org: Mutex::default(),
            fork_latency_ms_sum: AtomicU64::new(0),
            fork_latency_ms_count: AtomicU64::new(0),
            fork_latency_ms_bucket: std::array::from_fn(|_| AtomicU64::new(0)),
            cold_fork_latency_ms_sum: AtomicU64::new(0),
            cold_fork_latency_ms_count: AtomicU64::new(0),
            cold_fork_latency_ms_bucket: std::array::from_fn(|_| AtomicU64::new(0)),
            fork_attempts_total: Mutex::default(),
            warm_pool_hits: AtomicU64::new(0),
            warm_pool_misses: AtomicU64::new(0),
            stripe_events_total: Mutex::default(),
            dunning_blocked_total: Mutex::default(),
            network_tx_bytes_total_by_org: Mutex::default(),
            network_rx_bytes_total_by_org: Mutex::default(),
            network_blocked_connections_total_by_org: Mutex::default(),
        }
    }
}

impl Metrics {
    /// Fresh metrics, all counters at zero.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a successful fork: bump the per-token and per-org
    /// counters, the global latency sum/count, each histogram bucket
    /// the observation falls into, and the `2xx` attempt class.
    ///
    /// `org` is the calling org's id (e.g. `"acme"`); `token_fp` is
    /// the non-cryptographic fingerprint of the bearer token. Both
    /// are needed because billing rolls up per org while operator
    /// triage often needs per-token breakdown.
    pub fn record_fork(&self, token_fp: &str, org: &str, latency_ms: u64) {
        if let Ok(mut map) = self.forks_total.lock() {
            *map.entry(token_fp.to_owned()).or_insert(0) += 1;
        }
        if let Ok(mut map) = self.forks_by_org.lock() {
            map.entry(org.to_owned()).or_default().record(latency_ms);
        }
        // Cumulative histogram: bump every finite bucket whose upper
        // bound the observation does NOT exceed, THEN the count (which
        // doubles as the `+Inf` bucket), THEN the sum. Order matters:
        // a concurrent scrape that lands mid-write must never see
        // `_bucket{le="+Inf"} > _bucket{le=<finite>}` for an
        // observation that fits a finite bucket — the Prometheus
        // histogram contract requires monotonic non-decreasing
        // cumulative counts across `le`.
        for (i, &le) in FORK_LATENCY_BUCKETS_MS.iter().enumerate() {
            if latency_ms <= le {
                self.fork_latency_ms_bucket[i].fetch_add(1, Ordering::Relaxed);
            }
        }
        self.fork_latency_ms_count.fetch_add(1, Ordering::Relaxed);
        self.fork_latency_ms_sum
            .fetch_add(latency_ms, Ordering::Relaxed);
        self.record_fork_attempt("2xx");
    }

    /// Record a cold-path fork's wall-time into the cold histogram.
    /// Called in addition to `record_fork` on the fork request's
    /// cold-restore branch (warm-pool miss). Write order mirrors
    /// `record_fork`: finite buckets first, then count, then sum, so
    /// a scrape racing with the write never sees the `+Inf` bucket
    /// ahead of a finite bucket that should hold the observation.
    pub fn record_cold_fork_latency(&self, latency_ms: u64) {
        for (i, &le) in FORK_LATENCY_BUCKETS_MS.iter().enumerate() {
            if latency_ms <= le {
                self.cold_fork_latency_ms_bucket[i].fetch_add(1, Ordering::Relaxed);
            }
        }
        self.cold_fork_latency_ms_count
            .fetch_add(1, Ordering::Relaxed);
        self.cold_fork_latency_ms_sum
            .fetch_add(latency_ms, Ordering::Relaxed);
    }

    /// Record a fork attempt by HTTP status class ("2xx" / "4xx" /
    /// "5xx"). The class is accepted as `&str` rather than an enum so
    /// the call sites can stay terse, but cardinality is bounded here
    /// by rejecting anything not in the fixed set: an unknown class
    /// is silently dropped so a stray caller can't inflate label
    /// cardinality.
    ///
    /// `record_fork` and `record_throttled` call this internally;
    /// handlers that return an internal error before reaching those
    /// paths should call it directly with `"5xx"`.
    pub fn record_fork_attempt(&self, status_class: &str) {
        if !matches!(status_class, "2xx" | "4xx" | "5xx") {
            return;
        }
        if let Ok(mut map) = self.fork_attempts_total.lock() {
            *map.entry(status_class.to_owned()).or_insert(0) += 1;
        }
    }

    /// Record a fork attempt that was denied by dunning enforcement.
    /// Keyed by `(org, status)` — tuple key preserves both dimensions
    /// verbatim so a `|` in an org id can't corrupt the exposition.
    /// Called from `check_dunning_or_402` before the 402 response is
    /// built. Also bumps the `4xx` attempt class so the SLO
    /// denominator stays exact.
    pub fn record_dunning_block(&self, org: &str, status: &str) {
        if let Ok(mut map) = self.dunning_blocked_total.lock() {
            *map.entry((org.to_owned(), status.to_owned())).or_insert(0) += 1;
        }
        self.record_fork_attempt("4xx");
    }

    /// Record a fork attempt that was rejected by the quota. Splits
    /// across the per-token and per-org throttle counters and the
    /// `4xx` attempt class.
    pub fn record_throttled(&self, token_fp: &str, org: &str) {
        if let Ok(mut map) = self.throttled_total.lock() {
            *map.entry(token_fp.to_owned()).or_insert(0) += 1;
        }
        if let Ok(mut map) = self.throttled_total_by_org.lock() {
            *map.entry(org.to_owned()).or_insert(0) += 1;
        }
        self.record_fork_attempt("4xx");
    }

    /// Snapshot the per-org fork counters as `(org, count, total_ms)`
    /// triples. Used by `GET /v1/usage/by-org` to render the
    /// caller's billing-relevant totals without scraping `/metrics`.
    pub fn forks_by_org_snapshot(&self) -> Vec<(String, u64, u64)> {
        let mut rows: Vec<_> = match self.forks_by_org.lock() {
            Ok(map) => map
                .iter()
                .map(|(org, usage)| (org.clone(), usage.count, usage.total_ms))
                .collect(),
            Err(_) => return Vec::new(),
        };
        // Release the writer lock before sorting or formatting a scrape.
        rows.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        rows
    }

    /// Record a fork served from the warm pool.
    pub fn record_warm_hit(&self) {
        self.warm_pool_hits.fetch_add(1, Ordering::Relaxed);
    }

    /// Record a fork that fell through to a cold restore.
    pub fn record_warm_miss(&self) {
        self.warm_pool_misses.fetch_add(1, Ordering::Relaxed);
    }

    /// Record a Stripe webhook event, keyed by event type string.
    /// Called from the billing webhook handler regardless of whether
    /// there's a specific side effect — the counter is the operator's
    /// dashboard for "are we still receiving events" and, more
    /// importantly, "how many invoices are failing per hour".
    pub fn record_stripe_event(&self, event_type: &str) {
        if let Ok(mut map) = self.stripe_events_total.lock() {
            *map.entry(event_type.to_owned()).or_insert(0) += 1;
        }
    }

    /// Fold one sandbox's network usage delta into the per-org
    /// rollup. Called by the VM lifecycle hook at sandbox teardown
    /// (or periodically for long-running sandboxes) with the
    /// *delta* since the last fold — not the absolute counter. This
    /// keeps the Prometheus counter monotonic across a sandbox
    /// restart, where a fresh `NetworkUsageCounters` starts at 0.
    ///
    /// All three deltas may be 0 — a sandbox that opened no outbound
    /// connections still gets its tx/rx totals folded (which may also
    /// be 0 if no frames crossed the virtio-net device).
    pub fn record_network_usage(
        &self,
        org: &str,
        tx_delta: u64,
        rx_delta: u64,
        blocked_delta: u64,
    ) {
        if tx_delta > 0 {
            if let Ok(mut map) = self.network_tx_bytes_total_by_org.lock() {
                *map.entry(org.to_owned()).or_insert(0) += tx_delta;
            }
        }
        if rx_delta > 0 {
            if let Ok(mut map) = self.network_rx_bytes_total_by_org.lock() {
                *map.entry(org.to_owned()).or_insert(0) += rx_delta;
            }
        }
        if blocked_delta > 0 {
            if let Ok(mut map) = self.network_blocked_connections_total_by_org.lock() {
                *map.entry(org.to_owned()).or_insert(0) += blocked_delta;
            }
        }
    }

    /// Fold a sandbox's final network counters into per-org totals
    /// **at teardown only**.
    ///
    /// This reads the absolute counter values and adds them as deltas.
    /// That is correct **only** when the counters are about to be
    /// dropped (sandbox tearing down) — at that point "absolute" and
    /// "delta since last fold" are the same because there will be no
    /// next fold.
    ///
    /// Do **not** call this on a periodic tick against a live sandbox:
    /// each call would re-add the cumulative totals and the billing
    /// numbers would grow quadratically. For periodic reads of a live
    /// sandbox, track the last-seen values per sandbox and pass only
    /// the differences to [`record_network_usage`].
    pub fn fold_network_counters_at_teardown(
        &self,
        org: &str,
        counters: &vm_core::NetworkUsageCounters,
    ) {
        self.record_network_usage(
            org,
            counters.tx_bytes(),
            counters.rx_bytes(),
            counters.blocked_by_policy(),
        );
    }

    /// Read-only accessors (test-only — the scrape output is the
    /// production read path).
    #[cfg(test)]
    pub(crate) fn network_tx_bytes(&self, org: &str) -> u64 {
        self.network_tx_bytes_total_by_org
            .lock()
            .map(|m| m.get(org).copied().unwrap_or(0))
            .unwrap_or(0)
    }
    #[cfg(test)]
    pub(crate) fn network_rx_bytes(&self, org: &str) -> u64 {
        self.network_rx_bytes_total_by_org
            .lock()
            .map(|m| m.get(org).copied().unwrap_or(0))
            .unwrap_or(0)
    }
    #[cfg(test)]
    pub(crate) fn network_blocked(&self, org: &str) -> u64 {
        self.network_blocked_connections_total_by_org
            .lock()
            .map(|m| m.get(org).copied().unwrap_or(0))
            .unwrap_or(0)
    }

    /// Render the Prometheus text exposition for these metrics.
    pub fn render_text(&self) -> String {
        let mut out = String::with_capacity(512);

        out.push_str("# HELP nanovm_up Always 1 — process is alive.\n");
        out.push_str("# TYPE nanovm_up gauge\n");
        out.push_str("nanovm_up 1\n");

        out.push_str("# HELP nanovm_forks_total Successful forks (POST /v1/snapshots/:id/fork).\n");
        out.push_str("# TYPE nanovm_forks_total counter\n");
        if let Ok(map) = self.forks_total.lock() {
            for (fp, n) in sorted_pairs(&map) {
                let fp = escape_label(fp.as_str());
                let _ = writeln!(out, "nanovm_forks_total{{token=\"{fp}\"}} {n}");
            }
        }

        // Per-org rollup — the series the billing pipeline consumes.
        out.push_str(
            "# HELP nanovm_forks_total_by_org Successful forks, rolled up per org (billing dimension).\n",
        );
        out.push_str("# TYPE nanovm_forks_total_by_org counter\n");
        let usage = self.forks_by_org_snapshot();
        for (org, n, _) in &usage {
            let org = escape_label(org);
            let _ = writeln!(out, "nanovm_forks_total_by_org{{org=\"{org}\"}} {n}");
        }

        out.push_str(
            "# HELP nanovm_fork_latency_ms_sum_by_org Cumulative fork wall-time (ms), per org.\n",
        );
        out.push_str("# TYPE nanovm_fork_latency_ms_sum_by_org counter\n");
        for (org, _, n) in &usage {
            let org = escape_label(org);
            let _ = writeln!(
                out,
                "nanovm_fork_latency_ms_sum_by_org{{org=\"{org}\"}} {n}"
            );
        }

        out.push_str(
            "# HELP nanovm_fork_quota_throttled_total Fork attempts rejected by per-token quota.\n",
        );
        out.push_str("# TYPE nanovm_fork_quota_throttled_total counter\n");
        if let Ok(map) = self.throttled_total.lock() {
            for (fp, n) in sorted_pairs(&map) {
                let fp = escape_label(fp.as_str());
                let _ = writeln!(
                    out,
                    "nanovm_fork_quota_throttled_total{{token=\"{fp}\"}} {n}"
                );
            }
        }

        out.push_str(
            "# HELP nanovm_fork_quota_throttled_total_by_org Quota-rejected forks, per org.\n",
        );
        out.push_str("# TYPE nanovm_fork_quota_throttled_total_by_org counter\n");
        if let Ok(map) = self.throttled_total_by_org.lock() {
            for (org, n) in sorted_pairs(&map) {
                let org = escape_label(org.as_str());
                let _ = writeln!(
                    out,
                    "nanovm_fork_quota_throttled_total_by_org{{org=\"{org}\"}} {n}"
                );
            }
        }

        // Full histogram exposition: the `_bucket{le=…}` ladder
        // followed by the matching `_sum` and `_count`. Together
        // these three series satisfy the Prometheus histogram
        // contract, which is what `histogram_quantile(…)` needs.
        out.push_str("# HELP nanovm_fork_latency_ms Fork wall-time in milliseconds.\n");
        out.push_str("# TYPE nanovm_fork_latency_ms histogram\n");
        for (i, &le) in FORK_LATENCY_BUCKETS_MS.iter().enumerate() {
            let _ = writeln!(
                out,
                "nanovm_fork_latency_ms_bucket{{le=\"{le}\"}} {}",
                self.fork_latency_ms_bucket[i].load(Ordering::Relaxed)
            );
        }
        // The `+Inf` bucket count is, by Prometheus's definition, the
        // total number of observations — the same value we expose as
        // the histogram's _count below. Report both for parity with
        // every other Prometheus-generated histogram.
        let count = self.fork_latency_ms_count.load(Ordering::Relaxed);
        let _ = writeln!(out, "nanovm_fork_latency_ms_bucket{{le=\"+Inf\"}} {count}");
        let _ = writeln!(
            out,
            "nanovm_fork_latency_ms_sum {}",
            self.fork_latency_ms_sum.load(Ordering::Relaxed)
        );
        let _ = writeln!(out, "nanovm_fork_latency_ms_count {count}");

        out.push_str(
            "# HELP nanovm_cold_fork_latency_ms Fork wall-time for cold-path forks only (warm-pool misses).\n",
        );
        out.push_str("# TYPE nanovm_cold_fork_latency_ms histogram\n");
        for (i, &le) in FORK_LATENCY_BUCKETS_MS.iter().enumerate() {
            let _ = writeln!(
                out,
                "nanovm_cold_fork_latency_ms_bucket{{le=\"{le}\"}} {}",
                self.cold_fork_latency_ms_bucket[i].load(Ordering::Relaxed)
            );
        }
        let cold_count = self.cold_fork_latency_ms_count.load(Ordering::Relaxed);
        let _ = writeln!(
            out,
            "nanovm_cold_fork_latency_ms_bucket{{le=\"+Inf\"}} {cold_count}"
        );
        let _ = writeln!(
            out,
            "nanovm_cold_fork_latency_ms_sum {}",
            self.cold_fork_latency_ms_sum.load(Ordering::Relaxed)
        );
        let _ = writeln!(out, "nanovm_cold_fork_latency_ms_count {cold_count}");

        out.push_str(
            "# HELP nanovm_fork_attempts_total Fork attempts classified by HTTP status class.\n",
        );
        out.push_str("# TYPE nanovm_fork_attempts_total counter\n");
        if let Ok(map) = self.fork_attempts_total.lock() {
            for (class, n) in sorted_pairs(&map) {
                let class = escape_label(class.as_str());
                let _ = writeln!(out, "nanovm_fork_attempts_total{{status=\"{class}\"}} {n}");
            }
        }

        out.push_str("# HELP nanovm_warm_pool_hits_total Forks served from the warm pool.\n");
        out.push_str("# TYPE nanovm_warm_pool_hits_total counter\n");
        let _ = writeln!(
            out,
            "nanovm_warm_pool_hits_total {}",
            self.warm_pool_hits.load(Ordering::Relaxed)
        );
        out.push_str(
            "# HELP nanovm_warm_pool_misses_total Forks that fell through to a cold restore.\n",
        );
        out.push_str("# TYPE nanovm_warm_pool_misses_total counter\n");
        let _ = writeln!(
            out,
            "nanovm_warm_pool_misses_total {}",
            self.warm_pool_misses.load(Ordering::Relaxed)
        );

        out.push_str(
            "# HELP nanovm_stripe_webhook_events_total Stripe webhook events observed, by type.\n",
        );
        out.push_str("# TYPE nanovm_stripe_webhook_events_total counter\n");
        if let Ok(map) = self.stripe_events_total.lock() {
            for (event_type, n) in sorted_pairs(&map) {
                let event_type = escape_label(event_type.as_str());
                let _ = writeln!(
                    out,
                    "nanovm_stripe_webhook_events_total{{event_type=\"{event_type}\"}} {n}"
                );
            }
        }

        out.push_str(
            "# HELP nanovm_dunning_blocked_total Fork attempts denied by dunning enforcement (402).\n",
        );
        out.push_str("# TYPE nanovm_dunning_blocked_total counter\n");
        if let Ok(map) = self.dunning_blocked_total.lock() {
            // Deterministic exposition order: sort by (org, status)
            // so scrapes diff cleanly across runs.
            let mut rows: Vec<(&(String, String), u64)> =
                map.iter().map(|(k, n)| (k, *n)).collect();
            rows.sort_by(|a, b| a.0.cmp(b.0));
            for ((org, status), n) in rows {
                let org = escape_label(org.as_str());
                let status = escape_label(status.as_str());
                let _ = writeln!(
                    out,
                    "nanovm_dunning_blocked_total{{org=\"{org}\",status=\"{status}\"}} {n}"
                );
            }
        }

        out.push_str(
            "# HELP nanovm_network_tx_bytes_total_by_org Guest-originated bytes sent (host-side measurement).\n",
        );
        out.push_str("# TYPE nanovm_network_tx_bytes_total_by_org counter\n");
        if let Ok(map) = self.network_tx_bytes_total_by_org.lock() {
            for (org, n) in sorted_pairs(&map) {
                let org = escape_label(org.as_str());
                let _ = writeln!(
                    out,
                    "nanovm_network_tx_bytes_total_by_org{{org=\"{org}\"}} {n}"
                );
            }
        }

        out.push_str(
            "# HELP nanovm_network_rx_bytes_total_by_org Guest-delivered bytes (host-side measurement).\n",
        );
        out.push_str("# TYPE nanovm_network_rx_bytes_total_by_org counter\n");
        if let Ok(map) = self.network_rx_bytes_total_by_org.lock() {
            for (org, n) in sorted_pairs(&map) {
                let org = escape_label(org.as_str());
                let _ = writeln!(
                    out,
                    "nanovm_network_rx_bytes_total_by_org{{org=\"{org}\"}} {n}"
                );
            }
        }

        out.push_str(
            "# HELP nanovm_network_blocked_connections_total_by_org Outbound connection attempts refused by egress policy.\n",
        );
        out.push_str("# TYPE nanovm_network_blocked_connections_total_by_org counter\n");
        if let Ok(map) = self.network_blocked_connections_total_by_org.lock() {
            for (org, n) in sorted_pairs(&map) {
                let org = escape_label(org.as_str());
                let _ = writeln!(
                    out,
                    "nanovm_network_blocked_connections_total_by_org{{org=\"{org}\"}} {n}"
                );
            }
        }

        out
    }
}

/// Sort label values for deterministic exposition order (helps diffing
/// scrape outputs and asserting in tests).
fn sorted_pairs(map: &HashMap<String, u64>) -> Vec<(&String, u64)> {
    let mut v: Vec<_> = map.iter().map(|(k, n)| (k, *n)).collect();
    v.sort_by(|a, b| a.0.cmp(b.0));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_label_passes_through_ascii() {
        // Cheap path returns Borrowed; no allocation.
        let out = escape_label("acme");
        assert!(matches!(out, std::borrow::Cow::Borrowed("acme")));
    }

    #[test]
    fn escape_label_handles_quote_backslash_newline() {
        // The four characters the Prometheus exposition format actually
        // breaks on. `\r` is escaped defensively.
        assert_eq!(escape_label("a\"b").as_ref(), "a\\\"b");
        assert_eq!(escape_label("a\\b").as_ref(), "a\\\\b");
        assert_eq!(escape_label("a\nb").as_ref(), "a\\nb");
        assert_eq!(escape_label("a\rb").as_ref(), "a\\rb");
        // All four in one string, escape order matters.
        assert_eq!(escape_label("\\\"\n\r").as_ref(), "\\\\\\\"\\n\\r");
    }

    #[test]
    fn hostile_org_name_does_not_corrupt_exposition() {
        // Operator-controlled env value with a `"` and a `\n` should
        // round-trip into a single well-formed metric line.
        let m = Metrics::new();
        m.record_fork("tok-x-12", "ev\"il\nco", 1);
        let text = m.render_text();
        let line = text
            .lines()
            .find(|l| l.starts_with("nanovm_forks_total_by_org"))
            .expect("per-org line must exist");
        assert_eq!(line, "nanovm_forks_total_by_org{org=\"ev\\\"il\\nco\"} 1");
    }

    #[test]
    fn render_with_no_data_lists_only_help_lines_and_up_gauge() {
        let m = Metrics::new();
        let text = m.render_text();
        assert!(text.contains("nanovm_up 1"));
        assert!(text.contains("# TYPE nanovm_forks_total counter"));
        assert!(text.contains("nanovm_fork_latency_ms_sum 0"));
        assert!(text.contains("nanovm_fork_latency_ms_count 0"));
        // No labeled samples yet.
        assert!(!text.contains("nanovm_forks_total{"));
    }

    #[test]
    fn forks_accumulate_per_token_and_total_latency() {
        let m = Metrics::new();
        m.record_fork("tok-alpha-12", "acme", 7);
        m.record_fork("tok-alpha-12", "acme", 9);
        m.record_fork("tok-beta-12", "globex", 14);
        let text = m.render_text();
        assert!(text.contains("nanovm_forks_total{token=\"tok-alpha-12\"} 2"));
        assert!(text.contains("nanovm_forks_total{token=\"tok-beta-12\"} 1"));
        assert!(text.contains("nanovm_fork_latency_ms_sum 30"));
        assert!(text.contains("nanovm_fork_latency_ms_count 3"));
    }

    #[test]
    fn forks_roll_up_per_org_with_latency_sum() {
        let m = Metrics::new();
        m.record_fork("tok-alpha-12", "acme", 7);
        m.record_fork("tok-alpha-12", "acme", 9);
        m.record_fork("tok-beta-12", "globex", 14);
        let text = m.render_text();
        assert!(text.contains("nanovm_forks_total_by_org{org=\"acme\"} 2"));
        assert!(text.contains("nanovm_forks_total_by_org{org=\"globex\"} 1"));
        assert!(text.contains("nanovm_fork_latency_ms_sum_by_org{org=\"acme\"} 16"));
        assert!(text.contains("nanovm_fork_latency_ms_sum_by_org{org=\"globex\"} 14"));
    }

    #[test]
    fn stripe_events_accumulate_and_render_by_type() {
        let m = Metrics::new();
        m.record_stripe_event("invoice.paid");
        m.record_stripe_event("invoice.paid");
        m.record_stripe_event("invoice.payment_failed");
        m.record_stripe_event("customer.subscription.updated");
        let text = m.render_text();
        assert!(text.contains("# TYPE nanovm_stripe_webhook_events_total counter"));
        assert!(text.contains("nanovm_stripe_webhook_events_total{event_type=\"invoice.paid\"} 2"));
        assert!(text.contains(
            "nanovm_stripe_webhook_events_total{event_type=\"invoice.payment_failed\"} 1"
        ));
        assert!(text.contains(
            "nanovm_stripe_webhook_events_total{event_type=\"customer.subscription.updated\"} 1"
        ));
    }

    #[test]
    fn throttle_counters_are_separate_from_success() {
        let m = Metrics::new();
        m.record_fork("tok-alpha-12", "acme", 5);
        m.record_throttled("tok-alpha-12", "acme");
        m.record_throttled("tok-alpha-12", "acme");
        let text = m.render_text();
        assert!(text.contains("nanovm_forks_total{token=\"tok-alpha-12\"} 1"));
        assert!(
            text.contains("nanovm_fork_quota_throttled_total{token=\"tok-alpha-12\"} 2"),
            "throttle line missing:\n{text}"
        );
        assert!(text.contains("nanovm_fork_quota_throttled_total_by_org{org=\"acme\"} 2"));
    }

    #[test]
    fn concurrent_org_reports_pair_each_count_with_its_latency() {
        let m = Metrics::new();
        m.record_fork("fixture", "acme", 7);
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                start.wait();
                for _ in 0..2_000 {
                    m.record_fork("fixture", "acme", 7);
                }
            });
            start.wait();
            for _ in 0..256 {
                let rows = m.forks_by_org_snapshot();
                let (_, count, sum) = rows[0];
                assert_eq!(sum, count * 7, "inconsistent usage response");

                let text = m.render_text();
                let value = |metric: &str| {
                    let prefix = format!("{metric}{{org=\"acme\"}} ");
                    text.lines()
                        .find_map(|line| line.strip_prefix(&prefix))
                        .unwrap()
                        .parse::<u64>()
                        .unwrap()
                };
                assert_eq!(
                    value("nanovm_fork_latency_ms_sum_by_org"),
                    value("nanovm_forks_total_by_org") * 7,
                    "inconsistent Prometheus scrape"
                );
            }
        });
        assert_eq!(
            m.forks_by_org_snapshot(),
            [("acme".to_owned(), 2_001, 14_007)]
        );
    }

    #[test]
    fn forks_by_org_snapshot_returns_count_and_total_ms_per_org() {
        let m = Metrics::new();
        m.record_fork("tok-alpha-12", "acme", 7);
        m.record_fork("tok-alpha-12", "acme", 9);
        m.record_fork("tok-beta-12", "globex", 14);
        let snap = m.forks_by_org_snapshot();
        assert_eq!(
            snap,
            vec![("acme".to_owned(), 2, 16), ("globex".to_owned(), 1, 14),]
        );
    }

    #[test]
    fn histogram_buckets_are_cumulative_and_bound_by_count() {
        let m = Metrics::new();
        // Observations: 1 (→ every bucket), 50 (→ 50..+Inf), 200 (→ 200..+Inf),
        //              1500 (→ only +Inf).
        m.record_fork("tok-a-12", "acme", 1);
        m.record_fork("tok-a-12", "acme", 50);
        m.record_fork("tok-a-12", "acme", 200);
        m.record_fork("tok-a-12", "acme", 1500);
        let text = m.render_text();

        // le=1: only the first observation
        assert!(text.contains("nanovm_fork_latency_ms_bucket{le=\"1\"} 1"));
        // le=50: observations ≤ 50 ms = 2
        assert!(text.contains("nanovm_fork_latency_ms_bucket{le=\"50\"} 2"));
        // le=200: observations ≤ 200 ms = 3
        assert!(text.contains("nanovm_fork_latency_ms_bucket{le=\"200\"} 3"));
        // le=1000: 1500 still excluded
        assert!(text.contains("nanovm_fork_latency_ms_bucket{le=\"1000\"} 3"));
        // +Inf = _count = 4
        assert!(text.contains("nanovm_fork_latency_ms_bucket{le=\"+Inf\"} 4"));
        assert!(text.contains("nanovm_fork_latency_ms_count 4"));
        // Sum = 1 + 50 + 200 + 1500 = 1751
        assert!(text.contains("nanovm_fork_latency_ms_sum 1751"));
        // Cumulative invariant: each bucket count ≤ next one ≤ total count.
        for pair in FORK_LATENCY_BUCKETS_MS.windows(2) {
            let lo_idx = FORK_LATENCY_BUCKETS_MS
                .iter()
                .position(|&v| v == pair[0])
                .unwrap();
            let hi_idx = FORK_LATENCY_BUCKETS_MS
                .iter()
                .position(|&v| v == pair[1])
                .unwrap();
            let lo = m.fork_latency_ms_bucket[lo_idx].load(Ordering::Relaxed);
            let hi = m.fork_latency_ms_bucket[hi_idx].load(Ordering::Relaxed);
            assert!(lo <= hi, "buckets must be cumulative: {lo} ≤ {hi}");
        }
    }

    #[test]
    fn cold_histogram_is_separate_from_warm() {
        // The cold histogram captures only the cold-path subset, so
        // its _count stays below the all-path histogram when warm
        // hits are mixed in.
        let m = Metrics::new();
        m.record_fork("tok-a-12", "acme", 1); // warm (no cold record)
        m.record_fork("tok-a-12", "acme", 60); // cold (both)
        m.record_cold_fork_latency(60);
        m.record_fork("tok-a-12", "acme", 70); // cold (both)
        m.record_cold_fork_latency(70);
        let text = m.render_text();
        // All-path histogram sees 3 observations.
        assert!(text.contains("nanovm_fork_latency_ms_count 3"));
        // Cold-path histogram sees only the 2 cold observations.
        assert!(text.contains("nanovm_cold_fork_latency_ms_count 2"));
        // Cold sum = 60 + 70 = 130.
        assert!(text.contains("nanovm_cold_fork_latency_ms_sum 130"));
        // le=50 bucket has none of them (both > 50 ms).
        assert!(text.contains("nanovm_cold_fork_latency_ms_bucket{le=\"50\"} 0"));
        // le=100 catches both cold observations.
        assert!(text.contains("nanovm_cold_fork_latency_ms_bucket{le=\"100\"} 2"));
        // +Inf matches _count.
        assert!(text.contains("nanovm_cold_fork_latency_ms_bucket{le=\"+Inf\"} 2"));
    }

    #[test]
    fn fork_attempts_counted_per_status_class() {
        let m = Metrics::new();
        m.record_fork("tok-a-12", "acme", 5); // 2xx
        m.record_fork("tok-a-12", "acme", 7); // 2xx
        m.record_throttled("tok-a-12", "acme"); // 4xx
        m.record_dunning_block("acme", "unpaid"); // 4xx
        m.record_fork_attempt("5xx");
        let text = m.render_text();
        assert!(text.contains("nanovm_fork_attempts_total{status=\"2xx\"} 2"));
        assert!(text.contains("nanovm_fork_attempts_total{status=\"4xx\"} 2"));
        assert!(text.contains("nanovm_fork_attempts_total{status=\"5xx\"} 1"));
    }

    #[test]
    fn fork_attempt_ignores_unknown_status_class() {
        // Bounded cardinality: anything outside the fixed 2xx/4xx/5xx set
        // is dropped so a stray caller can't inflate the exposition.
        let m = Metrics::new();
        m.record_fork_attempt("1xx");
        m.record_fork_attempt("3xx");
        m.record_fork_attempt("418");
        m.record_fork_attempt("");
        let text = m.render_text();
        assert!(!text.contains("nanovm_fork_attempts_total{status=\"1xx\""));
        assert!(!text.contains("nanovm_fork_attempts_total{status=\"3xx\""));
        assert!(!text.contains("nanovm_fork_attempts_total{status=\"418\""));
    }

    #[test]
    fn exposition_is_deterministically_sorted_by_label() {
        let m = Metrics::new();
        m.record_fork("tok-zzz-12", "default", 1);
        m.record_fork("tok-aaa-12", "default", 1);
        let text = m.render_text();
        let aaa = text.find("tok-aaa-12").unwrap();
        let zzz = text.find("tok-zzz-12").unwrap();
        assert!(aaa < zzz, "labels must be alphabetically sorted");
    }

    #[test]
    fn record_network_usage_accumulates_per_org() {
        let m = Metrics::new();
        m.record_network_usage("acme", 100, 50, 1);
        m.record_network_usage("acme", 200, 75, 2);
        m.record_network_usage("globex", 10, 5, 0);
        assert_eq!(m.network_tx_bytes("acme"), 300);
        assert_eq!(m.network_rx_bytes("acme"), 125);
        assert_eq!(m.network_blocked("acme"), 3);
        assert_eq!(m.network_tx_bytes("globex"), 10);
        assert_eq!(m.network_blocked("globex"), 0);
    }

    #[test]
    fn fold_network_counters_at_teardown_reads_tx_rx_and_blocks() {
        let m = Metrics::new();
        let c = vm_core::NetworkUsageCounters::default();
        c.add_tx(42);
        c.add_rx(7);
        c.record_blocked();
        c.record_blocked();
        m.fold_network_counters_at_teardown("acme", &c);
        assert_eq!(m.network_tx_bytes("acme"), 42);
        assert_eq!(m.network_rx_bytes("acme"), 7);
        assert_eq!(m.network_blocked("acme"), 2);
    }

    #[test]
    fn network_counters_appear_in_prometheus_scrape() {
        let m = Metrics::new();
        m.record_network_usage("acme", 1_000_000, 2_500_000, 3);
        let text = m.render_text();
        assert!(text.contains("# TYPE nanovm_network_tx_bytes_total_by_org counter"));
        assert!(text.contains("nanovm_network_tx_bytes_total_by_org{org=\"acme\"} 1000000"));
        assert!(text.contains("nanovm_network_rx_bytes_total_by_org{org=\"acme\"} 2500000"));
        assert!(text.contains("nanovm_network_blocked_connections_total_by_org{org=\"acme\"} 3"));
    }

    #[test]
    fn zero_delta_does_not_create_series_for_the_org() {
        let m = Metrics::new();
        // All deltas zero — nothing should be inserted, so the
        // scrape does not emit a line for that org.
        m.record_network_usage("acme", 0, 0, 0);
        let text = m.render_text();
        assert!(!text.contains("nanovm_network_tx_bytes_total_by_org{org=\"acme\"}"));
    }
}
