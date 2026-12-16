//! [`Cluster`] backed by a real API server (server-side apply).

use crate::cluster::{Cluster, Error, Observed};
use crate::crd::{NanoVMDeployment, NanoVMDeploymentStatus, NanoVMSnapshot, NanoVMSnapshotStatus};
use crate::render::{digest, Desired, MANAGER};
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::autoscaling::v2::HorizontalPodAutoscaler;
use k8s_openapi::api::core::v1::{PersistentVolumeClaim, Pod, Secret};
use kube::api::{Api, DeleteParams, ListParams, Patch, PatchParams};
use kube::{Client, Resource};
use serde::Serialize;
use serde_json::json;

#[derive(Clone)]
pub struct KubeCluster {
    client: Client,
}

impl std::fmt::Debug for KubeCluster {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KubeCluster").finish_non_exhaustive()
    }
}

impl KubeCluster {
    pub fn new(client: Client) -> Self {
        Self { client }
    }

    fn api<K>(&self, ns: &str) -> Api<K>
    where
        K: Resource<Scope = kube::core::NamespaceResourceScope>,
        K::DynamicType: Default,
    {
        Api::namespaced(self.client.clone(), ns)
    }

    async fn ssa<K>(&self, ns: &str, obj: &K) -> Result<(), Error>
    where
        K: Resource<Scope = kube::core::NamespaceResourceScope>
            + Serialize
            + Clone
            + std::fmt::Debug
            + serde::de::DeserializeOwned,
        K::DynamicType: Default,
    {
        let name = obj.meta().name.clone().unwrap_or_default();
        let pp = PatchParams::apply(MANAGER).force();
        self.api::<K>(ns)
            .patch(&name, &pp, &Patch::Apply(obj))
            .await?;
        Ok(())
    }
}

impl Cluster for KubeCluster {
    async fn get_snapshot(&self, ns: &str, name: &str) -> Result<Option<NanoVMSnapshot>, Error> {
        Ok(self.api::<NanoVMSnapshot>(ns).get_opt(name).await?)
    }

    async fn tokens_digest(&self, ns: &str, name: &str) -> Result<Option<String>, Error> {
        let secret = self.api::<Secret>(ns).get_opt(name).await?;
        Ok(secret.map(|s| {
            digest(
                s.data
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(k, v)| (k, v.0)),
            )
        }))
    }

    async fn apply(&self, d: &Desired) -> Result<(), Error> {
        let ns = d.deployment.metadata.namespace.clone().unwrap_or_default();
        self.ssa(&ns, &d.config_map).await?;
        if let Some(pvc) = &d.pvc {
            self.ssa::<PersistentVolumeClaim>(&ns, pvc).await?;
        }
        self.ssa(&ns, &d.service).await?;
        self.ssa::<Deployment>(&ns, &d.deployment).await?;
        match &d.hpa {
            Some(h) => self.ssa::<HorizontalPodAutoscaler>(&ns, h).await?,
            None => {
                let name = d.deployment.metadata.name.clone().unwrap_or_default();
                let api = self.api::<HorizontalPodAutoscaler>(&ns);
                match api.delete(&name, &DeleteParams::default()).await {
                    Ok(_) => {}
                    Err(kube::Error::Api(e)) if e.code == 404 => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
        Ok(())
    }

    async fn observe(&self, ns: &str, name: &str) -> Result<Observed, Error> {
        let Some(dep) = self.api::<Deployment>(ns).get_opt(name).await? else {
            return Ok(Observed::default());
        };
        let st = dep.status.clone().unwrap_or_default();
        let selector = format!("app.kubernetes.io/instance={name},app.kubernetes.io/name=nanovm");
        let pods = self
            .api::<Pod>(ns)
            .list(&ListParams::default().labels(&selector))
            .await?;
        let restarts: i32 = pods
            .items
            .iter()
            .flat_map(|p| {
                p.status
                    .iter()
                    .flat_map(|s| s.container_statuses.iter().flatten())
            })
            .map(|c| c.restart_count)
            .sum();
        Ok(Observed {
            exists: true,
            generation: dep.metadata.generation.unwrap_or_default(),
            observed_generation: st.observed_generation.unwrap_or_default(),
            desired_replicas: dep.spec.as_ref().and_then(|s| s.replicas).unwrap_or(1),
            replicas: st.replicas.unwrap_or_default(),
            ready_replicas: st.ready_replicas.unwrap_or_default(),
            updated_replicas: st.updated_replicas.unwrap_or_default(),
            restarts,
        })
    }

    async fn consumers_of_snapshot(&self, ns: &str, snapshot: &str) -> Result<Vec<String>, Error> {
        let list = self
            .api::<NanoVMDeployment>(ns)
            .list(&ListParams::default())
            .await?;
        Ok(list
            .items
            .into_iter()
            .filter(|d| d.spec.snapshot_ref.as_deref() == Some(snapshot))
            .filter_map(|d| d.metadata.name)
            .collect())
    }

    async fn set_deployment_status(
        &self,
        ns: &str,
        name: &str,
        status: &NanoVMDeploymentStatus,
    ) -> Result<(), Error> {
        let body = json!({
            "apiVersion": NanoVMDeployment::api_version(&()),
            "kind": NanoVMDeployment::kind(&()),
            "metadata": {"name": name},
            "status": status,
        });
        let pp = PatchParams::apply("nanovm-operator-status").force();
        self.api::<NanoVMDeployment>(ns)
            .patch_status(name, &pp, &Patch::Apply(body))
            .await?;
        Ok(())
    }

    async fn set_snapshot_status(
        &self,
        ns: &str,
        name: &str,
        status: &NanoVMSnapshotStatus,
    ) -> Result<(), Error> {
        let body = json!({
            "apiVersion": NanoVMSnapshot::api_version(&()),
            "kind": NanoVMSnapshot::kind(&()),
            "metadata": {"name": name},
            "status": status,
        });
        let pp = PatchParams::apply("nanovm-operator-status").force();
        self.api::<NanoVMSnapshot>(ns)
            .patch_status(name, &pp, &Patch::Apply(body))
            .await?;
        Ok(())
    }
}
