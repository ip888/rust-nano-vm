//! Spec validation. Mirrors `nanovm.validate` in the Helm chart so the same
//! mistakes fail the same way, plus the operator-only autoscaling rules.

use crate::crd::{Backend, NanoVMDeploymentSpec, NanoVMSnapshotSpec};

/// True when the image reference names a registry host explicitly, so the
/// container runtime never falls back to Docker Hub.
pub fn image_has_registry(image: &str) -> bool {
    let name = image.split('@').next().unwrap_or(image);
    match name.split_once('/') {
        Some((host, _)) => host.contains('.') || host.contains(':') || host == "localhost",
        None => false,
    }
}

pub fn validate_snapshot(spec: &NanoVMSnapshotSpec) -> Vec<String> {
    let mut errs = Vec::new();
    let id = &spec.snapshot_id;
    // The control plane's /sandbox handler parses `NANOVM_SANDBOX_SNAPSHOT_ID`
    // (which the operator sources from this field) as a decimal `u64`;
    // anything else returns HTTP 400 at invoke time.
    // See `control-plane::sandbox::resolve_snapshot`.
    // Accepting broader strings here used to produce "snapshot accepted,
    // every request 400" workloads at reconcile time.
    if id.is_empty() || id.len() > 20 || id.parse::<u64>().is_err() {
        errs.push(
            "snapshotId must be a decimal u64 (the control-plane's runtime \
             snapshot identifier); the control plane rejects anything else \
             with HTTP 400 on invoke"
                .into(),
        );
    }
    if let Some(store) = &spec.store {
        if let Some(e) = store_error(store) {
            errs.push(e);
        }
    }
    errs
}

fn store_error(store: &str) -> Option<String> {
    let ok = store
        .strip_prefix("file:///")
        .is_some_and(|p| !p.is_empty())
        || store.strip_prefix("s3://").is_some_and(|p| !p.is_empty());
    (!ok).then(|| format!("store {store:?} must be file:///abs/path or s3://bucket[/prefix]"))
}

/// A resource request for `metric` (`"cpu"` or `"memory"`) is in
/// effect when either `resources.requests` names it, or
/// `resources.limits` names it (Kubernetes copies a limit to a
/// matching request when the explicit request is absent).
fn effective_request_set(spec: &NanoVMDeploymentSpec, metric: &str) -> bool {
    let Some(r) = &spec.resources else {
        return false;
    };
    let has = |map: &Option<std::collections::BTreeMap<_, _>>| {
        map.as_ref().is_some_and(|m| m.contains_key(metric))
    };
    has(&r.requests) || has(&r.limits)
}

/// Returns every problem found; an empty vector means the spec is valid.
pub fn validate_deployment(spec: &NanoVMDeploymentSpec) -> Vec<String> {
    let mut errs = Vec::new();
    if let Some(image) = &spec.image {
        if !image_has_registry(image) {
            errs.push(format!(
                "image {image:?} has no registry host; use a fully qualified reference (for example ghcr.io/org/name:tag or a private mirror)"
            ));
        }
    }
    if spec.tokens_secret_ref.name.is_empty() {
        errs.push("tokensSecretRef.name is required".into());
    }
    if spec.replicas < 0 {
        errs.push("replicas must be >= 0".into());
    }
    if spec.kvm.enabled && spec.kvm.device_plugin_request > 0 {
        errs.push(
            "kvm.enabled and kvm.devicePluginRequest are mutually exclusive — pick exactly one"
                .into(),
        );
    }
    if spec.backend == Backend::Fleet {
        if !spec.kvm.enabled && spec.kvm.device_plugin_request == 0 {
            errs.push(
                "backend=fleet needs /dev/kvm: set kvm.enabled=true or kvm.devicePluginRequest>=1"
                    .into(),
            );
        }
        if !spec.fleet.prerequisites_confirmed {
            errs.push("backend=fleet is opt-in: confirm /dev/kvm nodes, a delegated cgroup tree and a writable persistent volume exist (docs/production-runbook.md), then set fleet.prerequisitesConfirmed=true".into());
        }
    }
    if let Some(e) = store_error(&spec.config.snapshot_store) {
        errs.push(format!("config.{e}"));
    }
    if spec.persistence.enabled && spec.replicas > 1 {
        errs.push("persistence.enabled supports exactly one replica (ReadWriteOnce state, single-writer recovery journal); set replicas=1".into());
    }
    if spec.persistence.existing_claim.is_some() && !spec.persistence.enabled {
        errs.push("persistence.existingClaim is set but persistence.enabled=false".into());
    }
    if spec.persistence.enabled && spec.persistence.size.is_empty() {
        errs.push("persistence.size must not be empty".into());
    }
    if let Some(a) = &spec.autoscaling {
        if spec.persistence.enabled {
            errs.push(
                "autoscaling requires persistence.enabled=false: persistent state is single-writer"
                    .into(),
            );
        }
        if a.min_replicas < 1 || a.max_replicas < a.min_replicas {
            errs.push("autoscaling needs 1 <= minReplicas <= maxReplicas".into());
        }
        if a.target_cpu_utilization_percentage.is_none()
            && a.target_memory_utilization_percentage.is_none()
        {
            errs.push("autoscaling needs targetCPUUtilizationPercentage or targetMemoryUtilizationPercentage".into());
        }
        for (n, v) in [
            (
                "targetCpuUtilizationPercentage",
                a.target_cpu_utilization_percentage,
            ),
            (
                "targetMemoryUtilizationPercentage",
                a.target_memory_utilization_percentage,
            ),
        ] {
            if v.is_some_and(|v| !(1..=100).contains(&v)) {
                errs.push(format!("autoscaling.{n} must be within 1..=100"));
            }
        }
        // The HPA uses `Resource` metrics with target type `Utilization`,
        // which the HPA controller computes as `usage / request`. Without
        // effective requests for the selected metric the controller cannot
        // compute utilisation and the HPA never scales (silent failure
        // that only shows up in `kubectl describe hpa` with "FailedGet
        // ResourceMetric"). Rendering defaults `resources` to empty, so
        // we have to require the operator (or cluster-injected
        // `LimitRange`) to supply requests at spec time.
        for (metric, enabled) in [
            ("cpu", a.target_cpu_utilization_percentage.is_some()),
            ("memory", a.target_memory_utilization_percentage.is_some()),
        ] {
            if enabled && !effective_request_set(spec, metric) {
                errs.push(format!(
                    "autoscaling.target{metric_upper}UtilizationPercentage requires \
                     resources.requests.{metric} to be set (the HPA computes \
                     utilisation as usage/request and silently fails to scale \
                     without it)",
                    metric_upper = if metric == "cpu" { "CPU" } else { "Memory" }
                ));
            }
        }
    }
    if spec.warm_pool.per_snapshot.unwrap_or(0) > 0 && spec.snapshot_ref.is_none() {
        errs.push(
            "warmPool.perSnapshot needs snapshotRef so the pool has a source snapshot".into(),
        );
    }
    if !matches!(
        spec.service.type_.as_str(),
        "ClusterIP" | "NodePort" | "LoadBalancer"
    ) {
        errs.push("service.type must be ClusterIP, NodePort or LoadBalancer".into());
    }
    if !(1..=65535).contains(&spec.service.port) {
        errs.push("service.port must be within 1..=65535".into());
    }
    errs
}
