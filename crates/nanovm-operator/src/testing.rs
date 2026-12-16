//! In-memory [`Cluster`] used by unit and integration tests. It plays the
//! role of an API server plus the built-in Deployment controller: applying
//! a changed pod template bumps the generation and drops readiness until a
//! test calls [`FakeCluster::make_ready`].

use crate::cluster::{Cluster, Error, Observed};
use crate::crd::{NanoVMDeploymentStatus, NanoVMSnapshot, NanoVMSnapshotStatus};
use crate::render::Desired;
use std::collections::BTreeMap;
use std::sync::Mutex;

#[derive(Debug, Default)]
pub struct State {
    pub snapshots: BTreeMap<(String, String), NanoVMSnapshot>,
    pub secrets: BTreeMap<(String, String), String>,
    /// `(namespace, snapshotRef)` -> deployment names.
    pub consumers: BTreeMap<(String, String), Vec<String>>,
    pub applied: BTreeMap<(String, String), Desired>,
    pub observed: BTreeMap<(String, String), Observed>,
    pub deployment_status: BTreeMap<(String, String), NanoVMDeploymentStatus>,
    pub snapshot_status: BTreeMap<(String, String), NanoVMSnapshotStatus>,
    pub apply_count: usize,
    pub status_writes: usize,
}

#[derive(Debug, Default)]
pub struct FakeCluster {
    pub state: Mutex<State>,
}

fn key(ns: &str, name: &str) -> (String, String) {
    (ns.to_string(), name.to_string())
}

impl FakeCluster {
    pub fn put_secret(&self, ns: &str, name: &str, digest: &str) {
        self.state
            .lock()
            .unwrap()
            .secrets
            .insert(key(ns, name), digest.into());
    }
    pub fn remove_secret(&self, ns: &str, name: &str) {
        self.state.lock().unwrap().secrets.remove(&key(ns, name));
    }
    pub fn put_snapshot(&self, ns: &str, snap: NanoVMSnapshot) {
        let name = snap.metadata.name.clone().unwrap();
        self.state
            .lock()
            .unwrap()
            .snapshots
            .insert(key(ns, &name), snap);
    }
    pub fn remove_snapshot(&self, ns: &str, name: &str) {
        self.state.lock().unwrap().snapshots.remove(&key(ns, name));
    }
    pub fn set_consumers(&self, ns: &str, snapshot: &str, names: &[&str]) {
        self.state.lock().unwrap().consumers.insert(
            key(ns, snapshot),
            names.iter().map(|s| s.to_string()).collect(),
        );
    }
    /// Marks every desired replica ready and the rollout complete.
    pub fn make_ready(&self, ns: &str, name: &str) {
        let mut s = self.state.lock().unwrap();
        if let Some(o) = s.observed.get_mut(&key(ns, name)) {
            o.observed_generation = o.generation;
            o.replicas = o.desired_replicas;
            o.ready_replicas = o.desired_replicas;
            o.updated_replicas = o.desired_replicas;
        }
    }
    /// Simulates the container crashing: pods restart and are not ready.
    pub fn crash(&self, ns: &str, name: &str) {
        let mut s = self.state.lock().unwrap();
        if let Some(o) = s.observed.get_mut(&key(ns, name)) {
            o.ready_replicas = 0;
            o.restarts += 1;
        }
    }
    pub fn applied(&self, ns: &str, name: &str) -> Option<Desired> {
        self.state
            .lock()
            .unwrap()
            .applied
            .get(&key(ns, name))
            .cloned()
    }
    pub fn deployment_status(&self, ns: &str, name: &str) -> Option<NanoVMDeploymentStatus> {
        self.state
            .lock()
            .unwrap()
            .deployment_status
            .get(&key(ns, name))
            .cloned()
    }
    pub fn snapshot_status(&self, ns: &str, name: &str) -> Option<NanoVMSnapshotStatus> {
        self.state
            .lock()
            .unwrap()
            .snapshot_status
            .get(&key(ns, name))
            .cloned()
    }
}

impl Cluster for FakeCluster {
    async fn get_snapshot(&self, ns: &str, name: &str) -> Result<Option<NanoVMSnapshot>, Error> {
        Ok(self
            .state
            .lock()
            .unwrap()
            .snapshots
            .get(&key(ns, name))
            .cloned())
    }

    async fn tokens_digest(&self, ns: &str, name: &str) -> Result<Option<String>, Error> {
        Ok(self
            .state
            .lock()
            .unwrap()
            .secrets
            .get(&key(ns, name))
            .cloned())
    }

    async fn apply(&self, d: &Desired) -> Result<(), Error> {
        let ns = d.deployment.metadata.namespace.clone().unwrap_or_default();
        let name = d.deployment.metadata.name.clone().unwrap_or_default();
        let mut s = self.state.lock().unwrap();
        s.apply_count += 1;
        let k = key(&ns, &name);
        let template_changed = s
            .applied
            .get(&k)
            .map(|old| {
                old.deployment.spec.as_ref().map(|x| &x.template)
                    != d.deployment.spec.as_ref().map(|x| &x.template)
            })
            .unwrap_or(true);
        let spec = d.deployment.spec.clone().unwrap_or_default();
        let desired_replicas = match (&d.hpa, spec.replicas) {
            (_, Some(r)) => r,
            (Some(h), None) => h.spec.as_ref().and_then(|s| s.min_replicas).unwrap_or(1),
            (None, None) => 1,
        };
        let existing = s.observed.get(&k).cloned();
        let o = s.observed.entry(k.clone()).or_default();
        o.exists = true;
        if existing.is_none() || template_changed {
            o.generation += 1;
            o.ready_replicas = 0;
            o.updated_replicas = 0;
        }
        o.desired_replicas = desired_replicas;
        s.applied.insert(k, d.clone());
        Ok(())
    }

    async fn observe(&self, ns: &str, name: &str) -> Result<Observed, Error> {
        Ok(self
            .state
            .lock()
            .unwrap()
            .observed
            .get(&key(ns, name))
            .cloned()
            .unwrap_or_default())
    }

    async fn consumers_of_snapshot(&self, ns: &str, snapshot: &str) -> Result<Vec<String>, Error> {
        Ok(self
            .state
            .lock()
            .unwrap()
            .consumers
            .get(&key(ns, snapshot))
            .cloned()
            .unwrap_or_default())
    }

    async fn set_deployment_status(
        &self,
        ns: &str,
        name: &str,
        status: &NanoVMDeploymentStatus,
    ) -> Result<(), Error> {
        let mut s = self.state.lock().unwrap();
        s.status_writes += 1;
        s.deployment_status.insert(key(ns, name), status.clone());
        Ok(())
    }

    async fn set_snapshot_status(
        &self,
        ns: &str,
        name: &str,
        status: &NanoVMSnapshotStatus,
    ) -> Result<(), Error> {
        let mut s = self.state.lock().unwrap();
        s.status_writes += 1;
        s.snapshot_status.insert(key(ns, name), status.clone());
        Ok(())
    }
}
