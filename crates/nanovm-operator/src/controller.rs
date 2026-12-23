//! Wires the reconcilers into kube-rs controllers.

use crate::cluster::Error;
use crate::crd::{NanoVMDeployment, NanoVMSnapshot};
use crate::kube_cluster::KubeCluster;
use crate::metrics::OperatorMetrics;
use crate::reconcile::{reconcile_deployment, reconcile_snapshot, Outcome};
use crate::render::RenderOptions;
use futures::StreamExt;
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::autoscaling::v2::HorizontalPodAutoscaler;
use k8s_openapi::api::core::v1::{ConfigMap, Service};
use kube::runtime::controller::Action;
use kube::runtime::reflector::ObjectRef;
use kube::runtime::{watcher, Controller};
use kube::{Api, Client, ResourceExt};
use std::sync::Arc;
use std::time::Duration;
use tracing::{error, info};

const ERROR_RETRY: Duration = Duration::from_secs(15);

#[derive(Debug)]
pub struct Ctx {
    cluster: KubeCluster,
    opts: RenderOptions,
    metrics: Arc<OperatorMetrics>,
}

fn action(o: Outcome) -> Action {
    o.map_or_else(Action::await_change, Action::requeue)
}

async fn deployment_reconciler(obj: Arc<NanoVMDeployment>, ctx: Arc<Ctx>) -> Result<Action, Error> {
    let ns = obj.namespace().unwrap_or_default();
    let name = obj.name_any();
    if obj.metadata.deletion_timestamp.is_some() {
        // Children carry owner references; the garbage collector removes
        // them. The state PVC is intentionally retained (see docs).
        // Drop the per-deployment gauge so the observed set tracks
        // what is live — leaving it set would leak membership forever
        // across recreates with the same name.
        ctx.metrics.forget_deployment(&ns, &name);
        return Ok(Action::await_change());
    }
    let result = reconcile_deployment(&ctx.cluster, &obj, &ctx.opts).await;
    match &result {
        Ok(_) => {
            ctx.metrics.record_reconcile("NanoVMDeployment", "ok");
            ctx.metrics.record_deployment_observed(&ns, &name);
        }
        Err(_) => {
            ctx.metrics.record_reconcile("NanoVMDeployment", "error");
            // Still mark it as observed: a deployment that only ever
            // errors must stay visible on the per-tenant alert path,
            // otherwise a chronic-error tenant is silently invisible.
            ctx.metrics.record_deployment_observed(&ns, &name);
        }
    }
    result.map(action)
}

async fn snapshot_reconciler(obj: Arc<NanoVMSnapshot>, ctx: Arc<Ctx>) -> Result<Action, Error> {
    if obj.metadata.deletion_timestamp.is_some() {
        return Ok(Action::await_change());
    }
    let result = reconcile_snapshot(&ctx.cluster, &obj).await;
    match &result {
        Ok(_) => ctx.metrics.record_reconcile("NanoVMSnapshot", "ok"),
        Err(_) => ctx.metrics.record_reconcile("NanoVMSnapshot", "error"),
    }
    result.map(action)
}

fn on_error<K: ResourceExt>(obj: Arc<K>, err: &Error, _ctx: Arc<Ctx>) -> Action {
    error!(object = %obj.name_any(), %err, "reconcile failed");
    Action::requeue(ERROR_RETRY)
}

fn scoped<K>(client: &Client, namespace: &Option<String>) -> Api<K>
where
    K: kube::Resource<Scope = kube::core::NamespaceResourceScope>,
    K::DynamicType: Default,
{
    match namespace {
        Some(ns) => Api::namespaced(client.clone(), ns),
        None => Api::all(client.clone()),
    }
}

/// Runs both controllers until SIGTERM/SIGINT.
pub async fn run(
    client: Client,
    opts: RenderOptions,
    namespace: Option<String>,
    metrics: Arc<OperatorMetrics>,
) {
    let ctx = Arc::new(Ctx {
        cluster: KubeCluster::new(client.clone()),
        opts,
        metrics,
    });
    let wc = watcher::Config::default();
    let nvds: Api<NanoVMDeployment> = scoped(&client, &namespace);
    let snaps: Api<NanoVMSnapshot> = scoped(&client, &namespace);

    let dep_ctrl = Controller::new(nvds.clone(), wc.clone());
    let nvd_store = dep_ctrl.store();
    let deployments = dep_ctrl
        .owns(scoped::<Deployment>(&client, &namespace), wc.clone())
        .owns(scoped::<Service>(&client, &namespace), wc.clone())
        .owns(scoped::<ConfigMap>(&client, &namespace), wc.clone())
        .owns(
            scoped::<HorizontalPodAutoscaler>(&client, &namespace),
            wc.clone(),
        )
        .watches(snaps.clone(), wc.clone(), move |snap| {
            let name = snap.name_any();
            let ns = snap.namespace();
            nvd_store
                .state()
                .into_iter()
                .filter(|d| {
                    d.namespace() == ns && d.spec.snapshot_ref.as_deref() == Some(name.as_str())
                })
                .map(|d| ObjectRef::from_obj(&*d))
                .collect::<Vec<_>>()
        })
        .shutdown_on_signal()
        .run(deployment_reconciler, on_error, ctx.clone())
        .for_each(|r| async move {
            match r {
                Ok((o, _)) => info!(object = %o.name, "reconciled NanoVMDeployment"),
                Err(e) => error!(%e, "NanoVMDeployment controller error"),
            }
        });

    let snapshots = Controller::new(snaps, wc.clone())
        .watches(nvds, wc, |d| {
            d.spec.snapshot_ref.as_ref().map(|r| {
                let mut o = ObjectRef::<NanoVMSnapshot>::new(r);
                o.namespace = d.namespace();
                o
            })
        })
        .shutdown_on_signal()
        .run(snapshot_reconciler, on_error, ctx)
        .for_each(|r| async move {
            match r {
                Ok((o, _)) => info!(object = %o.name, "reconciled NanoVMSnapshot"),
                Err(e) => error!(%e, "NanoVMSnapshot controller error"),
            }
        });

    tokio::join!(deployments, snapshots);
}
