//! Reconciliation for NanoVMDeployment and NanoVMSnapshot.

use crate::cluster::{Cluster, Error};
use crate::conditions::{now, set_condition};
use crate::crd::{
    NanoVMDeployment, NanoVMDeploymentStatus, NanoVMSnapshot, NanoVMSnapshotStatus,
    ResolvedSnapshot,
};
use crate::render::{render, RenderInput, RenderOptions};
use crate::validate::{validate_deployment, validate_snapshot};
use kube::ResourceExt;
use std::time::Duration;

pub const REQUEUE_READY: Duration = Duration::from_secs(60);
pub const REQUEUE_PENDING: Duration = Duration::from_secs(10);

/// `None` means "wait for the next watch event" (nothing time-based to do).
pub type Outcome = Option<Duration>;

fn ns_of(nvd: &impl ResourceExt) -> String {
    nvd.namespace().unwrap_or_else(|| "default".into())
}

pub async fn reconcile_deployment<C: Cluster>(
    c: &C,
    nvd: &NanoVMDeployment,
    opts: &RenderOptions,
) -> Result<Outcome, Error> {
    let ns = ns_of(nvd);
    let name = nvd.name_any();
    let generation = nvd.metadata.generation;
    let prev = nvd.status.clone().unwrap_or_default();
    let mut st = prev.clone();
    let at = now();
    st.observed_generation = generation;
    st.service_name = Some(name.clone());

    let errs = validate_deployment(&nvd.spec);
    if !errs.is_empty() {
        let msg = errs.join("; ");
        st.phase = Some("Invalid".into());
        set_condition(
            &mut st.conditions,
            "Accepted",
            false,
            "InvalidSpec",
            msg.clone(),
            generation,
            &at,
        );
        set_condition(
            &mut st.conditions,
            "Ready",
            false,
            "InvalidSpec",
            msg,
            generation,
            &at,
        );
        write_deployment_status(c, &ns, &name, &prev, st).await?;
        return Ok(None);
    }
    set_condition(
        &mut st.conditions,
        "Accepted",
        true,
        "Valid",
        "spec accepted",
        generation,
        &at,
    );

    // Snapshot resolution. A deleted/invalid snapshot never tears down a
    // running workload: it keeps the last rendered snapshot and degrades.
    let mut degraded = false;
    let resolved: Option<ResolvedSnapshot> = match &nvd.spec.snapshot_ref {
        None => {
            st.conditions.retain(|c| c.type_ != "SnapshotResolved");
            None
        }
        Some(r) => {
            let found = c
                .get_snapshot(&ns, r)
                .await?
                .filter(|s| validate_snapshot(&s.spec).is_empty());
            match found {
                Some(s) => {
                    set_condition(
                        &mut st.conditions,
                        "SnapshotResolved",
                        true,
                        "Resolved",
                        format!("snapshot {r} resolved"),
                        generation,
                        &at,
                    );
                    Some(ResolvedSnapshot {
                        name: r.clone(),
                        snapshot_id: s.spec.snapshot_id.clone(),
                        store: s.spec.store.clone(),
                        warm_pool_per_snapshot: s.spec.warm_pool_per_snapshot,
                    })
                }
                None => {
                    let last = prev.resolved_snapshot.clone().filter(|p| &p.name == r);
                    degraded = true;
                    let msg = if last.is_some() {
                        format!("snapshot {r} missing or invalid; keeping last resolved snapshot")
                    } else {
                        format!("snapshot {r} missing or invalid")
                    };
                    set_condition(
                        &mut st.conditions,
                        "SnapshotResolved",
                        false,
                        "SnapshotUnavailable",
                        msg,
                        generation,
                        &at,
                    );
                    if last.is_none() {
                        return hold(
                            c,
                            &ns,
                            &name,
                            &prev,
                            st,
                            generation,
                            &at,
                            "SnapshotUnavailable",
                        )
                        .await;
                    }
                    last
                }
            }
        }
    };

    // Check the tokens Secret BEFORE committing the newly resolved
    // snapshot to `st.resolved_snapshot`. If the Secret is missing /
    // empty, we're going to `hold()` without applying the Desired,
    // and persisting the fresh resolved snapshot on that path can
    // later make the operator roll out a snapshot it never actually
    // applied (if it disappears before the Secret appears). Keep
    // the previous resolved snapshot visible until the apply path
    // commits to a new one.
    let secret = &nvd.spec.tokens_secret_ref.name;
    let Some(tokens_digest) = c.tokens_digest(&ns, secret).await? else {
        set_condition(
            &mut st.conditions,
            "TokensReady",
            false,
            "SecretNotFound",
            format!("secret {secret} not found or has no usable tokens"),
            generation,
            &at,
        );
        // Preserve prev.resolved_snapshot so later reconciliations
        // don't lose the last successfully-rendered snapshot on
        // transient Secret outages.
        st.resolved_snapshot = prev.resolved_snapshot.clone();
        return hold(c, &ns, &name, &prev, st, generation, &at, "SecretNotFound").await;
    };
    set_condition(
        &mut st.conditions,
        "TokensReady",
        true,
        "SecretFound",
        format!("secret {secret} present"),
        generation,
        &at,
    );
    // Safe to commit the resolved snapshot: we're about to apply.
    st.resolved_snapshot = resolved.clone();

    let desired = render(&RenderInput {
        nvd,
        snapshot: resolved.as_ref(),
        tokens_digest: &tokens_digest,
        opts,
    });
    c.apply(&desired).await?;
    st.warm_pool_per_snapshot = desired.warm_pool_per_snapshot;

    let obs = c.observe(&ns, &name).await?;
    st.replicas = obs.replicas;
    st.ready_replicas = obs.ready_replicas;
    st.restarts = obs.restarts;

    let rolled_out = obs.exists && obs.observed_generation >= obs.generation;
    let ready = rolled_out
        && obs.desired_replicas > 0
        && obs.ready_replicas >= obs.desired_replicas
        && obs.updated_replicas >= obs.desired_replicas;
    let recovering =
        obs.exists && obs.restarts > 0 && obs.ready_replicas == 0 && obs.desired_replicas > 0;
    let (phase, reason, msg) = if ready && degraded {
        (
            "Degraded",
            "SnapshotUnavailable",
            "workload ready but its snapshot is unavailable".to_string(),
        )
    } else if ready {
        (
            "Ready",
            "AllReplicasReady",
            format!(
                "{}/{} replicas ready",
                obs.ready_replicas, obs.desired_replicas
            ),
        )
    } else if obs.exists && obs.desired_replicas == 0 {
        (
            "Stopped",
            "ScaledToZero",
            "scaled to zero replicas".to_string(),
        )
    } else if recovering {
        (
            "Recovering",
            "PodRestarted",
            format!(
                "{} container restart(s); waiting for recovery journal replay and /readyz",
                obs.restarts
            ),
        )
    } else {
        (
            "Progressing",
            "RollingOut",
            format!(
                "{}/{} replicas ready",
                obs.ready_replicas, obs.desired_replicas
            ),
        )
    };
    st.phase = Some(phase.into());
    set_condition(
        &mut st.conditions,
        "Ready",
        ready && !degraded,
        reason,
        msg.clone(),
        generation,
        &at,
    );
    set_condition(
        &mut st.conditions,
        "Available",
        obs.ready_replicas > 0,
        if obs.ready_replicas > 0 {
            "MinimumReplicasAvailable"
        } else {
            "NoReadyReplicas"
        },
        msg.clone(),
        generation,
        &at,
    );
    set_condition(
        &mut st.conditions,
        "Progressing",
        !ready,
        if ready { "RolloutComplete" } else { reason },
        msg.clone(),
        generation,
        &at,
    );
    set_condition(
        &mut st.conditions,
        "Recovering",
        recovering,
        if recovering { "PodRestarted" } else { "Stable" },
        if recovering { msg } else { String::new() },
        generation,
        &at,
    );

    write_deployment_status(c, &ns, &name, &prev, st).await?;
    Ok(Some(if ready {
        REQUEUE_READY
    } else {
        REQUEUE_PENDING
    }))
}

/// Dependency missing: change nothing in the cluster, report why, retry.
#[allow(clippy::too_many_arguments)]
async fn hold<C: Cluster>(
    c: &C,
    ns: &str,
    name: &str,
    prev: &NanoVMDeploymentStatus,
    mut st: NanoVMDeploymentStatus,
    generation: Option<i64>,
    at: &k8s_openapi::apimachinery::pkg::apis::meta::v1::Time,
    reason: &str,
) -> Result<Outcome, Error> {
    let running = c.observe(ns, name).await?.exists;
    st.phase = Some(if running { "Degraded" } else { "Pending" }.into());
    let msg = if running {
        "dependency missing; leaving running workload untouched"
    } else {
        "dependency missing; workload not created yet"
    };
    set_condition(
        &mut st.conditions,
        "Ready",
        false,
        reason,
        msg,
        generation,
        at,
    );
    write_deployment_status(c, ns, name, prev, st).await?;
    Ok(Some(REQUEUE_PENDING))
}

async fn write_deployment_status<C: Cluster>(
    c: &C,
    ns: &str,
    name: &str,
    prev: &NanoVMDeploymentStatus,
    st: NanoVMDeploymentStatus,
) -> Result<(), Error> {
    if &st != prev {
        c.set_deployment_status(ns, name, &st).await?;
    }
    Ok(())
}

pub async fn reconcile_snapshot<C: Cluster>(
    c: &C,
    snap: &NanoVMSnapshot,
) -> Result<Outcome, Error> {
    let ns = ns_of(snap);
    let name = snap.name_any();
    let generation = snap.metadata.generation;
    let prev = snap.status.clone().unwrap_or_default();
    let mut st: NanoVMSnapshotStatus = prev.clone();
    let at = now();
    let errs = validate_snapshot(&snap.spec);
    st.observed_generation = generation;
    st.consumers = c.consumers_of_snapshot(&ns, &name).await?.len() as i32;
    if errs.is_empty() {
        st.phase = Some("Ready".into());
        set_condition(
            &mut st.conditions,
            "Ready",
            true,
            "Valid",
            "snapshot spec accepted",
            generation,
            &at,
        );
    } else {
        st.phase = Some("Invalid".into());
        set_condition(
            &mut st.conditions,
            "Ready",
            false,
            "InvalidSpec",
            errs.join("; "),
            generation,
            &at,
        );
    }
    let in_use = st.consumers > 0;
    set_condition(
        &mut st.conditions,
        "InUse",
        in_use,
        if in_use { "Referenced" } else { "Unreferenced" },
        format!("{} deployment(s) reference this snapshot", st.consumers),
        generation,
        &at,
    );
    if st != prev {
        c.set_snapshot_status(&ns, &name, &st).await?;
    }
    // Requeue periodically so `consumers` and `InUse` stay fresh
    // even when a NanoVMDeployment's snapshotRef is edited without
    // touching the snapshot itself: the controller watches
    // deployment events and maps only the CURRENT snapshotRef, so
    // the previous referenced snapshot never sees a watch event
    // when it loses its last consumer. A periodic requeue is the
    // cheapest correctness fix that doesn't require operator-wide
    // event bus plumbing.
    //
    // The cadence matches the deployment reconciler so operators
    // see one coherent refresh rhythm across both CRDs:
    // `REQUEUE_READY` for valid specs, `REQUEUE_PENDING` for
    // invalid ones where we want faster recovery after a fix.
    Ok(Some(if errs.is_empty() {
        REQUEUE_READY
    } else {
        REQUEUE_PENDING
    }))
}
