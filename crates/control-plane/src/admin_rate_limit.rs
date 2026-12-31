//! Per-org token-bucket rate limit for the admin surface.
//!
//! An `Admin` role can mint and revoke tokens for its org. Without a
//! cap the admin surface is a free lateral-movement primitive the
//! moment a single admin credential leaks: a compromised admin can
//! mint thousands of tokens before the operator notices. G13 of
//! `docs/threat-model.md` asks for a cheap defence-in-depth bucket.
//!
//! The implementation mirrors [`crate::fork_quota`] — the same
//! leaky-bucket semantics, keyed per-org. A dedicated module keeps
//! the fork path and the admin path independent: tuning one does not
//! impact the other, and the admin path does not need the per-plan
//! burst overrides the fork path carries.
//!
//! # Env
//!
//! - `NANOVM_ADMIN_RPS`   — sustained org-level admin-request rate in
//!   requests per second. Defaults to `1.0` (one admin write per
//!   org per second, sustained).
//! - `NANOVM_ADMIN_BURST` — bucket capacity in requests. Defaults to
//!   `ceil(RPS)` with a floor of `5`, so interactive bursts (a few
//!   back-to-back key rotations during an incident) are not blocked.
//!
//! `NANOVM_ADMIN_RPS=0` or `NANOVM_ADMIN_BURST=0` disables the limit entirely. Operators in
//! front of a shared rate-limiter (Envoy / ingress) can set it there
//! instead.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

/// Default sustained admin-request rate per org, in requests per
/// second. Chosen so a stray script loop on a leaked admin token
/// cannot mint more than `N` keys per `N` seconds.
pub const DEFAULT_ADMIN_RPS: f64 = 1.0;
/// Minimum burst capacity. A lower floor would starve legitimate
/// operators mid-incident.
pub const DEFAULT_ADMIN_BURST_FLOOR: u32 = 5;

#[derive(Debug, Clone)]
struct Bucket {
    tokens: f64,
    last_refill: Instant,
}

impl Bucket {
    fn new(burst: f64) -> Self {
        Self {
            tokens: burst,
            last_refill: Instant::now(),
        }
    }
}

/// Per-org admin-request rate limit. Shared across handlers via
/// `Arc<AdminRateLimit>`.
#[derive(Debug)]
pub struct AdminRateLimit {
    rps: f64,
    burst: f64,
    buckets: Mutex<HashMap<String, Bucket>>,
}

impl AdminRateLimit {
    /// Construct a new limit with the given sustained rate and burst
    /// capacity. `rps <= 0.0`, `!rps.is_finite()`, or `burst == 0`
    /// disable the limit — the alternative would be a bucket that
    /// permanently returns 429 to every caller, which is worse than
    /// a quiet pass-through for a mis-tuned limit.
    pub fn new(rps: f64, burst: u32) -> Self {
        let rps = if rps.is_finite() && rps > 0.0 && burst > 0 {
            rps
        } else {
            0.0
        };
        Self {
            rps,
            burst: f64::from(burst),
            buckets: Mutex::new(HashMap::new()),
        }
    }

    /// Build from env vars (`NANOVM_ADMIN_RPS`, `NANOVM_ADMIN_BURST`),
    /// falling back to the defaults documented in the module header.
    pub fn from_env() -> Self {
        let rps = std::env::var("NANOVM_ADMIN_RPS")
            .ok()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(DEFAULT_ADMIN_RPS);
        let burst = std::env::var("NANOVM_ADMIN_BURST")
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or_else(|| rps.ceil().max(f64::from(DEFAULT_ADMIN_BURST_FLOOR)) as u32);
        Self::new(rps, burst)
    }

    /// `true` when the limit is disabled (`rps = 0`).
    pub fn is_disabled(&self) -> bool {
        self.rps <= 0.0
    }

    /// Try to consume one admin-request token from the per-org bucket.
    /// Returns `Err(retry_after_secs)` (rounded up, minimum 1) when the
    /// bucket is empty. `org == None` (no principal yet — auth-off
    /// mode or a route that runs before org resolution) passes
    /// through unchanged.
    pub fn try_acquire(&self, org: Option<&str>) -> Result<(), u64> {
        if self.is_disabled() {
            return Ok(());
        }
        let Some(key) = org else { return Ok(()) };
        let mut buckets = self
            .buckets
            .lock()
            .expect("admin-rate-limit mutex poisoned");
        let bucket = buckets
            .entry(key.to_owned())
            .or_insert_with(|| Bucket::new(self.burst));
        let now = Instant::now();
        let elapsed = now.duration_since(bucket.last_refill).as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * self.rps).min(self.burst);
        bucket.last_refill = now;
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            Ok(())
        } else {
            let deficit = 1.0 - bucket.tokens;
            let secs = (deficit / self.rps).ceil().max(1.0) as u64;
            Err(secs)
        }
    }
}

impl Default for AdminRateLimit {
    fn default() -> Self {
        Self::from_env()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread::sleep;
    use std::time::Duration;

    #[test]
    fn disabled_limit_passes_everything() {
        let q = AdminRateLimit::new(0.0, 0);
        for _ in 0..1000 {
            assert!(q.try_acquire(Some("org-a")).is_ok());
        }
    }

    #[test]
    fn no_org_means_limit_skipped() {
        let q = AdminRateLimit::new(1.0, 1);
        for _ in 0..1000 {
            assert!(q.try_acquire(None).is_ok());
        }
    }

    #[test]
    fn burst_then_throttle() {
        let q = AdminRateLimit::new(1.0, 3);
        assert!(q.try_acquire(Some("a")).is_ok());
        assert!(q.try_acquire(Some("a")).is_ok());
        assert!(q.try_acquire(Some("a")).is_ok());
        let retry = q.try_acquire(Some("a")).unwrap_err();
        assert!(retry >= 1);
    }

    #[test]
    fn buckets_are_isolated_between_orgs() {
        let q = AdminRateLimit::new(1.0, 1);
        assert!(q.try_acquire(Some("a")).is_ok());
        // `b` has its own bucket.
        assert!(q.try_acquire(Some("b")).is_ok());
        assert!(q.try_acquire(Some("a")).is_err());
        assert!(q.try_acquire(Some("b")).is_err());
    }

    #[test]
    fn refill_restores_tokens_over_time() {
        let q = AdminRateLimit::new(10.0, 1);
        assert!(q.try_acquire(Some("a")).is_ok());
        assert!(q.try_acquire(Some("a")).is_err());
        sleep(Duration::from_millis(150));
        assert!(q.try_acquire(Some("a")).is_ok());
    }
}
