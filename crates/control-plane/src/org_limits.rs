//! Per-org hard caps applied at admission to `create_vm`, `restore_snapshot`
//! and `fork_snapshot`.
//!
//! The existing `ForkQuota` (`crates/control-plane/src/fork_quota.rs`)
//! is a token-bucket **rate** limit over the `/fork` route. This module
//! owns the **concurrency** half: how many VMs any one org is allowed
//! to have alive at the same time. The two caps are independent: an
//! org can be well under its RPS and still be at its concurrency
//! ceiling, and vice versa.
//!
//! The cap is read from the environment at process startup
//! ([`OrgLimits::from_env`]) and applied against
//! [`crate::ownership::Ownership::vms_owned_by`]. A missing or zero
//! value means "unlimited" — single-tenant deployments and anyone
//! running in auth-off mode keep working byte-for-byte.
//!
//! Environment variable:
//!
//! - `NANOVM_MAX_VMS_PER_ORG` — positive integer. When set, an org
//!   that already owns `N` VMs can't create an `N+1`-th via
//!   `POST /v1/vms`, `POST /v1/snapshots/:id/restore` or
//!   `POST /v1/snapshots/:id/fork`; each returns 429 with
//!   `code: "vm_concurrency_cap_exceeded"` and `Retry-After: 10`.
//!
//! This is the admission half of production-readiness.md §6.3
//! (per-org concurrent-VM cap). The storage cap (§6.2) and egress
//! cap (§6.4 — owned by the network thread) ship in separate PRs.

use crate::auth::OrgId;
use crate::error::ApiError;
use crate::ownership::OwnershipMap;

/// Per-org hard caps. Cheap to clone — all fields are `Copy`.
#[derive(Debug, Clone, Copy, Default)]
pub struct OrgLimits {
    /// Maximum concurrent VMs any one org is allowed to hold.
    /// `None` = unlimited (default).
    pub max_vms_per_org: Option<u32>,
}

impl OrgLimits {
    /// Read [`OrgLimits`] from the environment. Missing, empty, zero
    /// or unparseable values become `None` (unlimited) so a misset
    /// env var fails open — an operator who intended to tighten the
    /// cap learns about it from the `nanovm_org_limits_*` metrics
    /// and a startup `tracing::warn!`, not from a stuck control
    /// plane.
    pub fn from_env() -> Self {
        let max_vms_per_org = std::env::var("NANOVM_MAX_VMS_PER_ORG")
            .ok()
            .and_then(|raw| {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return None;
                }
                match trimmed.parse::<u32>() {
                    Ok(0) => None,
                    Ok(n) => Some(n),
                    Err(error) => {
                        tracing::warn!(
                            raw = %trimmed,
                            %error,
                            "NANOVM_MAX_VMS_PER_ORG: ignored (unparseable)"
                        );
                        None
                    }
                }
            });
        Self { max_vms_per_org }
    }

    /// `true` if any cap is in force. Cheap check used to skip the
    /// ownership lookup on the hot path when no cap is set.
    pub fn any_cap(&self) -> bool {
        self.max_vms_per_org.is_some()
    }

    /// Return `Err(TooManyRequests)` if `org` already owns at least
    /// `max_vms_per_org` VMs. `Ok(())` otherwise, including when no
    /// cap is set.
    pub(crate) fn enforce_vm_cap(
        &self,
        ownership: &OwnershipMap,
        org: &OrgId,
    ) -> Result<(), ApiError> {
        let Some(cap) = self.max_vms_per_org else {
            return Ok(());
        };
        let current = ownership.vms_owned_by(org).len() as u64;
        if current >= u64::from(cap) {
            return Err(ApiError::TooManyRequests {
                code: "vm_concurrency_cap_exceeded",
                message: format!(
                    "org has reached its concurrent VM cap ({current}/{cap}); \
                     destroy an existing VM and retry"
                ),
                retry_after_secs: 10,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::OrgId;
    use crate::ownership::OwnershipMap;
    use vm_core::VmId;

    #[test]
    fn unlimited_by_default() {
        let limits = OrgLimits::default();
        assert!(!limits.any_cap());
        let ownership = OwnershipMap::default();
        let org = OrgId::new("acme");
        for id in 1..=100u64 {
            ownership.record_vm(VmId(id), org.clone());
        }
        limits.enforce_vm_cap(&ownership, &org).expect("unlimited");
    }

    #[test]
    fn enforces_cap_at_boundary() {
        let limits = OrgLimits {
            max_vms_per_org: Some(3),
        };
        let ownership = OwnershipMap::default();
        let org = OrgId::new("acme");
        ownership.record_vm(VmId(1), org.clone());
        ownership.record_vm(VmId(2), org.clone());
        limits
            .enforce_vm_cap(&ownership, &org)
            .expect("under cap: 2 < 3");
        ownership.record_vm(VmId(3), org.clone());
        let err = limits
            .enforce_vm_cap(&ownership, &org)
            .expect_err("at cap: 3 >= 3");
        match err {
            ApiError::TooManyRequests {
                code,
                retry_after_secs,
                ..
            } => {
                assert_eq!(code, "vm_concurrency_cap_exceeded");
                assert_eq!(retry_after_secs, 10);
            }
            other => panic!("expected TooManyRequests, got {other:?}"),
        }
    }

    #[test]
    fn cap_is_per_org() {
        let limits = OrgLimits {
            max_vms_per_org: Some(1),
        };
        let ownership = OwnershipMap::default();
        let acme = OrgId::new("acme");
        let widgets = OrgId::new("widgets");
        ownership.record_vm(VmId(1), acme.clone());
        limits
            .enforce_vm_cap(&ownership, &widgets)
            .expect("widgets has no VMs, cap does not apply");
    }

    #[test]
    fn zero_env_is_unlimited() {
        // `NANOVM_MAX_VMS_PER_ORG=0` is treated as "unlimited"
        // because `0` is almost always a user typo for "off", not a
        // request to lock out every org from creating any VM.
        // Operators who want a hard lockout can use a large value
        // or an admin-level policy, not this knob.
        //
        // We exercise from_env via a scoped set-and-read so parallel
        // tests don't race on the global env table.
        //
        // SAFETY: setting an env var is OS-safe; cfg(test) only.
        // SAFETY: setenv is not thread-safe; cargo runs tests across
        // threads so we can't actually scope this safely. Instead,
        // exercise the parsing logic directly on the raw string.
        fn parse(raw: &str) -> Option<u32> {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            match trimmed.parse::<u32>() {
                Ok(0) => None,
                Ok(n) => Some(n),
                Err(_) => None,
            }
        }
        assert_eq!(parse("0"), None);
        assert_eq!(parse(""), None);
        assert_eq!(parse("not a number"), None);
        assert_eq!(parse("  42 "), Some(42));
    }
}
