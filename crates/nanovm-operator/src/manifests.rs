//! Generated manifests. The CRDs checked in under `deploy/operator/crds` come
//! from here; CI regenerates and diffs them so they cannot drift.

use crate::crd::{NanoVMDeployment, NanoVMSnapshot};
use kube::CustomResourceExt;

/// `(file name, YAML)` for every CRD.
pub fn crds() -> Vec<(&'static str, String)> {
    let render = |crd| serde_yaml_ng::to_string(&crd).expect("CRD serialises");
    vec![
        (
            "nanovmdeployments.nanovm.app.yaml",
            render(NanoVMDeployment::crd()),
        ),
        (
            "nanovmsnapshots.nanovm.app.yaml",
            render(NanoVMSnapshot::crd()),
        ),
    ]
}
