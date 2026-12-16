//! The seam between reconciliation logic and the Kubernetes API.
//!
//! Reconcilers only talk to [`Cluster`]. Production uses
//! [`crate::kube_cluster::KubeCluster`]; tests use [`crate::testing::FakeCluster`],
//! an in-memory API server stand-in, so the whole control loop is exercised
//! without a cluster.

use crate::crd::{NanoVMDeploymentStatus, NanoVMSnapshot, NanoVMSnapshotStatus};
use crate::render::Desired;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("kubernetes api: {0}")]
    Kube(#[from] kube::Error),
    #[error("{0}")]
    Other(String),
}

/// What the operator can see of the running workload.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Observed {
    pub exists: bool,
    pub generation: i64,
    pub observed_generation: i64,
    pub desired_replicas: i32,
    pub replicas: i32,
    pub ready_replicas: i32,
    pub updated_replicas: i32,
    /// Container restarts summed over the workload's pods.
    pub restarts: i32,
}

#[allow(async_fn_in_trait)]
pub trait Cluster {
    async fn get_snapshot(&self, ns: &str, name: &str) -> Result<Option<NanoVMSnapshot>, Error>;
    /// Digest of the tokens Secret's data, `None` when the Secret is absent.
    async fn tokens_digest(&self, ns: &str, name: &str) -> Result<Option<String>, Error>;
    /// Server-side-apply every child object; delete the HPA when `hpa` is `None`.
    async fn apply(&self, desired: &Desired) -> Result<(), Error>;
    async fn observe(&self, ns: &str, name: &str) -> Result<Observed, Error>;
    /// Names of NanoVMDeployments in `ns` whose `snapshotRef` is `snapshot`.
    async fn consumers_of_snapshot(&self, ns: &str, snapshot: &str) -> Result<Vec<String>, Error>;
    async fn set_deployment_status(
        &self,
        ns: &str,
        name: &str,
        status: &NanoVMDeploymentStatus,
    ) -> Result<(), Error>;
    async fn set_snapshot_status(
        &self,
        ns: &str,
        name: &str,
        status: &NanoVMSnapshotStatus,
    ) -> Result<(), Error>;
}
