# Service Level Objectives

This document defines the service level objectives (SLOs) for
`nanovm-control-plane` and the error-budget policy that follows from
them. It is the canonical reference for the recording and alert rules
in [`deploy/prometheus/slo-rules.yaml`](../deploy/prometheus/slo-rules.yaml)
and the panels in
[`deploy/grafana/dashboards/nanovm-slo.json`](../deploy/grafana/dashboards/nanovm-slo.json).

SLOs here describe the **control-plane** (the HTTP surface that
answers `/v1/snapshots/:id/fork`). Guest-side latency is reported
separately in `BENCHMARKS.md`; it is bounded by the control plane's
own fork latency plus guest boot.

## Scope and audience

The SLOs are the contract between the operator of a nanovm fleet and
the services that call it. They are measured on the series that
`crates/control-plane/src/metrics.rs` emits on `/metrics`, not on
synthetic probes, so an operator who deploys the stock Helm chart
with the stock scrape config gets them end-to-end.

Customers consuming a managed nanovm service inherit these targets
unless the operator publishes stricter ones.

## The SLIs

A service level indicator (SLI) is the raw measurement; an SLO is
the target on top of it. Every indicator below maps to a series that
the control plane already exports — no code change is required to
start measuring.

### SLI 1 — Availability

**Definition.** Fraction of 15-second scrape windows in which the
control plane exposes `nanovm_up == 1` on `:8080/metrics`.

Prometheus:

```
avg_over_time(nanovm_up[window]) # 1.0 → all windows up, 0.0 → all down
```

### SLI 2 — Fork success rate

**Definition.** Fraction of fork attempts that succeed (`2xx`) over
all fork attempts, using the explicit classification counter the
control plane exports.

Prometheus:

```
(
  sum(rate(nanovm_fork_attempts_total{status="2xx"}[window]))
  /
  sum(rate(nanovm_fork_attempts_total[window]))
) or on() vector(1)
```

The trailing `or on() vector(1)` fills a no-traffic window with 1.0
instead of returning no samples — a quiet window is scored 100 %,
not NaN. `clamp_min(denom, 1)` would be wrong here: rates are
per-second, so flooring at 1/s collapses the ratio toward 0 on any
low-traffic deployment.

**Known gap.** Pre-handler panics or middleware aborts that never
reach the metrics layer are not counted in either numerator or
denominator. In practice this is a rounding error; the indicator is
exact for every request the control plane classifies itself.

### SLI 3 — Fork latency (mean)

**Definition.** Mean wall-time of a successful fork call, in
milliseconds, measured server-side between request arrival and the
`201` response.

Prometheus:

```
(
  rate(nanovm_fork_latency_ms_sum[window])
  /
  rate(nanovm_fork_latency_ms_count[window])
) or on() vector(0)
```

Quiet windows resolve to 0 ms instead of absent so the latency alert
always sees a defined value.

For quantile SLOs, `nanovm_fork_latency_ms_bucket{le="…"}` ships the
full cumulative histogram ladder at `1, 2, 5, 10, 20, 50, 100, 200,
500, 1000, +Inf` ms. p95 and p99 use `histogram_quantile(…)` over
`rate(_bucket[window])`, aggregating across replicas with
`sum by (le)`:

```
histogram_quantile(
  0.95,
  sum by (le) (rate(nanovm_fork_latency_ms_bucket[window]))
) or on() vector(0)
```

### SLI 3d — Cold-fork p95 latency

**Definition.** p95 of fork wall-time **restricted to cold-path
forks** (requests that missed the warm pool and paid the full
snapshot restore). Separate from S3b because the product's headline
cold-start claim lives or dies on this number; warm pops would
otherwise bias the quantile toward sub-millisecond territory.

`nanovm_cold_fork_latency_ms_bucket{le="…"}` is a dedicated ladder
only bumped on the cold branch. p95:

```
histogram_quantile(
  0.95,
  sum by (le) (rate(nanovm_cold_fork_latency_ms_bucket[window]))
) or on() vector(0)
```

### SLI 4 — Warm-pool hit rate

**Definition.** Fraction of forks served from the pre-warmed pool
rather than falling through to a cold restore.

Prometheus:

```
(
  rate(nanovm_warm_pool_hits_total[window])
  /
  (
    rate(nanovm_warm_pool_hits_total[window])
      + rate(nanovm_warm_pool_misses_total[window])
  )
) or on() vector(1)
```

This is the headline knob for cost: a high hit rate means forks
land in sub-millisecond territory; a low hit rate means the pool is
either undersized or refilling too slowly.

## The SLOs

All targets are measured over a **rolling 30-day window** unless
noted otherwise. The recording rules compute shorter windows (5m,
30m, 1h, 2h, 6h, 1d, 3d, 30d) for multi-window burn-rate alerts.

| ID  | Indicator | Target | Window | Status |
| --- | --------- | ------ | ------ | ------ |
| S1  | Availability (`nanovm_up`) | ≥ **99.9 %** | 30d | committed |
| S2  | Fork success rate | ≥ **99.9 %** | 30d | committed |
| S3a | Fork mean latency | ≤ **80 ms** | 30d | committed |
| S3b | Fork p95 latency | ≤ **80 ms** | 30d | committed |
| S3c | Fork p99 latency | ≤ **150 ms** | 30d | committed |
| S3d | Cold-fork p95 latency (warm-pool miss only) | ≤ **50 ms** | 30d | committed |
| S4  | Warm-pool hit rate | ≥ **90 %** (when warm pool ≥ 1) | 30d | committed |

**Why these numbers.** The fork primitive's engineering target on KVM
+ MAP_PRIVATE is sub-millisecond when the pool has an entry ready;
cold restore floors around ~50 ms on commodity hardware. 80 ms as a
mean target assumes the warm pool is sized for peak traffic. Teams
running without a warm pool (`NANOVM_WARM_POOL_PER_SNAPSHOT=0`)
should relax S3a to ≤ 150 ms and drop S4. Operators customising
these targets edit this file and the recording rules in the same
commit.

## Error budget

For each committed SLO, the error budget over a 30-day window is
`1 − target`:

| SLO | Budget per 30d |
| --- | --------------- |
| S1 availability | 43 min 12 s of downtime |
| S2 success rate | 0.1 % of fork attempts |
| S3a mean latency | n/a — gauge, not event-count |
| S4 hit rate | 10 % of forks (when pool ≥ 1) |

Latency is a gauge SLI: there is no discrete "bad event" to count,
so no budget is spent per event. Instead S3a gates deploys and
feeds the latency burn alert directly off the rolling mean.

### Burn-rate alerting (Google SRE workbook model)

The recording rules compute the SLI over 5m, 30m, 1h, 2h, 6h, 1d,
3d, and 30d. Alerts fire when the short and long windows are both
burning budget faster than a given multiple of the baseline:

| Severity | Short/long windows | Burn multiple | Meaning |
| -------- | ------------------ | ------------- | ------- |
| critical | 5m & 1h | **14.4×** | budget exhausted in ~2h |
| critical | 30m & 6h | **6×** | budget exhausted in ~1d |
| warning  | 2h & 1d | **3×** | budget exhausted in ~3d |
| warning  | 6h & 3d | **1×** | budget exhausted on schedule |

A long-window condition is required on every alert to suppress
short spikes that aren't chewing the budget.

## Error-budget policy

The budget is a feature, not a shield. Use it or lose it — but when
it is close to exhausted, change behaviour.

1. **> 50 % budget remaining.** Normal operations. New features
   land on `main` after the usual CI gate.
2. **10–50 % budget remaining.** Reliability work takes
   precedence on the merge queue. New features still ship, but
   any PR that could plausibly affect S1–S4 gets an extra pair of
   eyes and a staged rollout.
3. **< 10 % budget remaining.** Feature freeze on the control
   plane crate. Only reliability, security, and documentation
   changes merge until the 30-day window rolls forward. The
   on-call engineer owns the exit decision.
4. **Budget exhausted.** Treat it as a sustained incident even
   without a page: write a short postmortem, link it from this
   file, and define one measurable follow-up that will reduce
   the probability of exhausting the budget next window.

The budget is read off the `nanovm:slo:budget_remaining_ratio`
recording rule on the SLO dashboard. The policy line a PR crosses
is enforced by the reviewer, not by CI.

## Review cadence

- **Monthly.** The on-call engineer walks the dashboard, confirms
  no recording rule has gone stale (e.g. series renamed), and
  files any budget-policy exits.
- **Quarterly.** Revisit the targets. If actual p95 latency has
  tracked ≤ 40 ms for an entire quarter with the pool sized
  normally, tighten S3b. If a target has been missed two quarters
  in a row, loosen it and document why — an SLO that lies is
  worse than one that is honest-but-lax.

## Follow-up work

- **5xx on the attempts counter.** `record_fork_attempt("5xx")` is
  called from inside `record_throttled` / `record_dunning_block` /
  `record_fork`, but internal errors that return before reaching
  those paths are not yet counted. Wiring a small axum middleware
  that records `"5xx"` on any `/v1/snapshots/:id/fork` response with
  status ≥ 500 closes the gap.
- **Per-op SLO breakdowns.** Right now SLOs roll up every snapshot
  id together. A per-snapshot or per-org SLO slice would need
  bounded-cardinality labels; the per-org rollups already exist
  (`nanovm_forks_total_by_org`) and can carry the SLI once a
  per-org recording rule lands.
- **Operator-side SLO metric.** `docs/STAGES.md` names an operator
  export that lets external observability alert on SLO budget burn
  per `NanoVMDeployment`. The control plane's `/metrics` already
  carries the raw signals; the operator layer adds a `/metrics`
  endpoint with per-deployment labels that cross-reference them so
  alerts can be scoped to a tenant without scraping two endpoints.

Each of these is a scoped follow-up and does not alter the semantics
of the SLOs committed above — it only tightens the measurement.
