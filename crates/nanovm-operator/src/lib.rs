//! Kubernetes operator for rust-nano-vm.
//!
//! Two CRDs (`nanovm.app/v1alpha1`): [`crd::NanoVMSnapshot`] and
//! [`crd::NanoVMDeployment`]. Reconciliation is split from the API client
//! through [`cluster::Cluster`] so it can be tested against an in-memory
//! cluster ([`testing::FakeCluster`]).

pub mod cluster;
pub mod conditions;
pub mod controller;
pub mod crd;
pub mod kube_cluster;
pub mod manifests;
pub mod metrics;
pub mod reconcile;
pub mod render;
pub mod testing;
pub mod validate;
