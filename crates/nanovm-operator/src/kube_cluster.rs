//! [`Cluster`] backed by a real API server (server-side apply).

use crate::cluster::{Cluster, Error, Observed};
use crate::crd::{NanoVMDeployment, NanoVMDeploymentStatus, NanoVMSnapshot, NanoVMSnapshotStatus};
use crate::render::{digest, Desired, MANAGER};
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::autoscaling::v2::HorizontalPodAutoscaler;
use k8s_openapi::api::core::v1::{PersistentVolumeClaim, Pod, Secret};
use kube::api::{Api, DeleteParams, ListParams, Patch, PatchParams, Preconditions};
use kube::{Client, Resource};
use serde::Serialize;
use serde_json::json;

/// Secret key the control plane reads at startup.
/// `control-plane::auth::ApiTokens::from_env` parses this as a CSV;
/// if the parsed set is empty, every request is accepted as admin
/// of the `default` org (see `auth.rs:803-810`). We MUST NOT mark
/// `TokensReady` on a Secret that reduces to zero usable tokens,
/// because the operator's `tokens_digest` return value is the gate
/// that tells reconciliation it is safe to roll out a workload.
const TOKENS_SECRET_KEY: &str = "NANOVM_API_TOKENS";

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
        let Some(secret) = self.api::<Secret>(ns).get_opt(name).await? else {
            // Secret absent — hold rollout.
            return Ok(None);
        };
        let data = secret.data.unwrap_or_default();
        // Mirror `control-plane::auth::parse_env_entry` semantics
        // closely enough that a Secret the control plane will treat
        // as "empty → auth disabled" also fails `TokensReady` here.
        // Only count entries that would yield a non-empty bearer
        // token (the `:org` prefix and `@role` suffix are optional,
        // the token itself can't be empty).
        let usable = data
            .get(TOKENS_SECRET_KEY)
            .and_then(|raw| std::str::from_utf8(&raw.0).ok())
            .map(|s| s.split(',').filter(|e| entry_is_usable(e)).count())
            .unwrap_or(0);
        if usable == 0 {
            return Ok(None);
        }
        Ok(Some(digest(data.into_iter().map(|(k, v)| (k, v.0)))))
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
                // Only delete an HPA this NanoVMDeployment actually
                // owns. A same-named HPA that belongs to an unrelated
                // workload would otherwise be nuked on every
                // reconciliation. We identify ownership by the parent
                // CR UID, which render.rs places in every child's
                // ownerReferences via `meta(..., owned=true)`.
                let existing = match api.get_opt(&name).await? {
                    Some(h) => h,
                    None => return Ok(()),
                };
                let our_uids: Vec<String> = d
                    .deployment
                    .metadata
                    .owner_references
                    .as_deref()
                    .unwrap_or(&[])
                    .iter()
                    .map(|o| o.uid.clone())
                    .collect();
                let belongs_to_us = existing
                    .metadata
                    .owner_references
                    .as_deref()
                    .unwrap_or(&[])
                    .iter()
                    .any(|o| our_uids.iter().any(|u| u == &o.uid));
                if !belongs_to_us {
                    // HPA with this name exists but is not ours — do
                    // nothing. The sibling workload keeps its HPA.
                    return Ok(());
                }
                // Resource-version + UID preconditions guard against
                // the race where someone replaces the HPA between our
                // GET and our DELETE: the apiserver refuses our delete
                // if the object we observed is no longer the one on
                // disk.
                let dp = DeleteParams {
                    preconditions: Some(Preconditions {
                        uid: existing.metadata.uid.clone(),
                        resource_version: existing.metadata.resource_version.clone(),
                    }),
                    ..DeleteParams::default()
                };
                match api.delete(&name, &dp).await {
                    Ok(_) => {}
                    Err(kube::Error::Api(e)) if e.code == 404 || e.code == 409 => {}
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

/// Decide whether one CSV entry from `NANOVM_API_TOKENS` would survive
/// `control-plane::auth::parse_env_entry` as a bona-fide token (i.e.
/// its bearer-token string is non-empty). Mirrors that parser enough
/// that a Secret the control plane would see as "auth disabled" also
/// fails the operator's `TokensReady` precondition.
///
/// Accepted shapes per the control-plane docs:
///   `tok`                       → default org, admin role
///   `org:tok`                   → named org, admin role
///   `org:tok@role`              → explicit role (admin/developer/viewer)
///
/// Entries are trimmed. `@role` is only recognised as a suffix when
/// the tail matches a known role name. `org:tok` splits on the first
/// `:`; a bare `:tok` folds the org to `default` with `tok` as token.
fn entry_is_usable(entry: &str) -> bool {
    let body = entry.trim();
    if body.is_empty() {
        return false;
    }
    let body_no_role = match body.rsplit_once('@') {
        Some((head, tail)) if is_role_name(tail) => head,
        _ => body,
    };
    let token = match body_no_role.split_once(':') {
        Some((_, tok)) => tok.trim(),
        None => body_no_role.trim(),
    };
    !token.is_empty()
}

fn is_role_name(tail: &str) -> bool {
    matches!(
        tail.trim().to_ascii_lowercase().as_str(),
        "admin" | "developer" | "viewer"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_is_usable_rejects_empty_and_role_only_variants() {
        assert!(!entry_is_usable(""));
        assert!(!entry_is_usable("   "));
        assert!(!entry_is_usable(":"));
        assert!(!entry_is_usable("acme:"));
        assert!(!entry_is_usable("acme:   @admin"));
        assert!(!entry_is_usable("@admin"));
    }

    #[test]
    fn entry_is_usable_accepts_each_shape() {
        assert!(entry_is_usable("tok"));
        assert!(entry_is_usable("acme:tok"));
        assert!(entry_is_usable("acme:tok@admin"));
        assert!(entry_is_usable("acme:tok@developer"));
        assert!(entry_is_usable("acme:tok@viewer"));
        assert!(entry_is_usable("  padded-tok  "));
        // Role-looking suffix on a tokenful body still accepts.
        assert!(entry_is_usable("sk-live:abc"));
    }
}
