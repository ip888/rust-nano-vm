//! Prometheus exposition for the operator.
//!
//! The operator itself does not carry the fork/latency SLO signals —
//! those live on the control plane's `/metrics`. The point of this
//! endpoint is to give external observability a per-`NanoVMDeployment`
//! handle so an alert rule can be scoped to a tenant without scraping
//! two endpoints and joining by label.
//!
//! Exposed series:
//!
//! - `nanovm_operator_up 1` — heartbeat.
//! - `nanovm_operator_reconciliations_total{kind, result}` — every
//!   reconcile call, classified by CRD kind (`NanoVMDeployment` /
//!   `NanoVMSnapshot`) and result (`ok` / `error`). Rate gives
//!   reconcile throughput; `result="error"` over total is the
//!   reconciler's own error budget.
//! - `nanovm_operator_deployment_observed{namespace, name}` — gauge
//!   fixed at 1 while the operator has reconciled the deployment at
//!   least once. Scoped per-deployment so an SLO rule can filter by
//!   `{namespace="…", name="…"}` without touching the control
//!   plane's series.
//!
//! Labels follow the same conventions as the control plane: bounded
//! cardinality (kind × result is 4 series; deployment labels are
//! bounded by the number of CRs the operator manages), no untrusted
//! user input, deterministic sort order so scrape diffs are clean.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::sync::Mutex;

/// Operator-wide metrics, owned by the controller and shared with the
/// HTTP server via `Arc<OperatorMetrics>`.
#[derive(Debug, Default)]
pub struct OperatorMetrics {
    /// Reconcile counter keyed by `(kind, result)`. Tuple key for the
    /// same reason as the control-plane `dunning_blocked_total`: a `|`
    /// in either dimension can't corrupt the exposition split.
    reconciliations: Mutex<HashMap<(String, String), u64>>,
    /// Set of `(namespace, name)` deployments that have reconciled at
    /// least once. `BTreeSet` keeps iteration order deterministic for
    /// render output.
    deployments_observed: Mutex<BTreeSet<(String, String)>>,
}

impl OperatorMetrics {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a reconcile result. `kind` is the CRD kind (e.g.
    /// `"NanoVMDeployment"`); `result` is `"ok"` or `"error"`.
    /// Unknown values are accepted but keep cardinality bounded by
    /// the callers — only four strings should ever appear.
    pub fn record_reconcile(&self, kind: &str, result: &str) {
        if let Ok(mut map) = self.reconciliations.lock() {
            *map.entry((kind.to_owned(), result.to_owned())).or_insert(0) += 1;
        }
    }

    /// Mark that a `NanoVMDeployment` has been reconciled at least
    /// once. Idempotent; the gauge always reads 1 once added.
    pub fn record_deployment_observed(&self, namespace: &str, name: &str) {
        if let Ok(mut set) = self.deployments_observed.lock() {
            set.insert((namespace.to_owned(), name.to_owned()));
        }
    }

    /// Drop a deployment from the observed gauge set. Called from the
    /// reconciler on the deletion-timestamp branch so the gauge
    /// tracks reality — otherwise deployments that have been deleted
    /// (and names that have been recreated) accumulate forever and
    /// the per-tenant alert path over-reports membership.
    pub fn forget_deployment(&self, namespace: &str, name: &str) {
        if let Ok(mut set) = self.deployments_observed.lock() {
            set.remove(&(namespace.to_owned(), name.to_owned()));
        }
    }

    /// Render the Prometheus text exposition.
    pub fn render_text(&self) -> String {
        let mut out = String::with_capacity(256);

        out.push_str("# HELP nanovm_operator_up Always 1 while the operator is serving.\n");
        out.push_str("# TYPE nanovm_operator_up gauge\n");
        out.push_str("nanovm_operator_up 1\n");

        out.push_str(
            "# HELP nanovm_operator_reconciliations_total Reconcile calls by CRD kind and result.\n",
        );
        out.push_str("# TYPE nanovm_operator_reconciliations_total counter\n");
        if let Ok(map) = self.reconciliations.lock() {
            let mut rows: Vec<(&(String, String), u64)> =
                map.iter().map(|(k, n)| (k, *n)).collect();
            rows.sort_by(|a, b| a.0.cmp(b.0));
            for ((kind, result), n) in rows {
                let kind = escape_label(kind.as_str());
                let result = escape_label(result.as_str());
                let _ = writeln!(
                    out,
                    "nanovm_operator_reconciliations_total{{kind=\"{kind}\",result=\"{result}\"}} {n}"
                );
            }
        }

        out.push_str(
            "# HELP nanovm_operator_deployment_observed 1 once the operator has reconciled this NanoVMDeployment.\n",
        );
        out.push_str("# TYPE nanovm_operator_deployment_observed gauge\n");
        if let Ok(set) = self.deployments_observed.lock() {
            for (namespace, name) in set.iter() {
                let namespace = escape_label(namespace.as_str());
                let name = escape_label(name.as_str());
                let _ = writeln!(
                    out,
                    "nanovm_operator_deployment_observed{{namespace=\"{namespace}\",name=\"{name}\"}} 1"
                );
            }
        }

        out
    }
}

/// Escape a string for use as a Prometheus label value (same rules as
/// the control-plane exposer). Returns `Cow::Borrowed` on the common
/// path.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_up_gauge_without_observations() {
        let m = OperatorMetrics::new();
        let text = m.render_text();
        assert!(text.contains("nanovm_operator_up 1"));
        assert!(text.contains("# TYPE nanovm_operator_reconciliations_total counter"));
        assert!(!text.contains("nanovm_operator_reconciliations_total{"));
    }

    #[test]
    fn reconciliations_accumulate_per_kind_and_result() {
        let m = OperatorMetrics::new();
        m.record_reconcile("NanoVMDeployment", "ok");
        m.record_reconcile("NanoVMDeployment", "ok");
        m.record_reconcile("NanoVMDeployment", "error");
        m.record_reconcile("NanoVMSnapshot", "ok");
        let text = m.render_text();
        assert!(text.contains(
            "nanovm_operator_reconciliations_total{kind=\"NanoVMDeployment\",result=\"ok\"} 2"
        ));
        assert!(text.contains(
            "nanovm_operator_reconciliations_total{kind=\"NanoVMDeployment\",result=\"error\"} 1"
        ));
        assert!(text.contains(
            "nanovm_operator_reconciliations_total{kind=\"NanoVMSnapshot\",result=\"ok\"} 1"
        ));
    }

    #[test]
    fn deployment_observed_is_idempotent_and_sorted() {
        let m = OperatorMetrics::new();
        m.record_deployment_observed("tenant-b", "api");
        m.record_deployment_observed("tenant-a", "api");
        m.record_deployment_observed("tenant-a", "api"); // idempotent
        let text = m.render_text();
        let a_pos = text.find("namespace=\"tenant-a\"").expect("tenant-a line");
        let b_pos = text.find("namespace=\"tenant-b\"").expect("tenant-b line");
        assert!(a_pos < b_pos, "deployments must be alphabetical");
        // Idempotent — only one line per deployment.
        assert_eq!(text.matches("namespace=\"tenant-a\"").count(), 1);
    }

    #[test]
    fn forget_deployment_removes_from_observed_set() {
        let m = OperatorMetrics::new();
        m.record_deployment_observed("tenant-a", "api");
        m.record_deployment_observed("tenant-b", "api");
        m.forget_deployment("tenant-a", "api");
        let text = m.render_text();
        assert!(!text.contains("namespace=\"tenant-a\""));
        assert!(text.contains("namespace=\"tenant-b\""));
        // Idempotent — forgetting an absent deployment is a no-op.
        m.forget_deployment("tenant-a", "api");
        m.forget_deployment("never-recorded", "x");
    }

    #[test]
    fn label_values_are_escaped() {
        let m = OperatorMetrics::new();
        m.record_deployment_observed("ev\"il\nns", "api");
        let text = m.render_text();
        assert!(text.contains("namespace=\"ev\\\"il\\nns\""));
    }
}
