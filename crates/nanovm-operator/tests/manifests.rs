//! Checked-in manifests must match the code: CRDs are generated, samples must
//! validate, and the RBAC must cover every resource the operator touches.

use nanovm_operator::crd::{NanoVMDeployment, NanoVMSnapshot};
use nanovm_operator::validate::{validate_deployment, validate_snapshot};
use std::path::PathBuf;

fn op_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../deploy/operator")
}

#[test]
fn checked_in_crds_match_generated() {
    for (name, yaml) in nanovm_operator::manifests::crds() {
        let on_disk = std::fs::read_to_string(op_dir().join("crds").join(name)).expect(name);
        assert_eq!(
            on_disk, yaml,
            "{name} is stale: cargo run -p nanovm-operator -- crds --out-dir deploy/operator/crds"
        );
    }
}

#[test]
fn samples_are_valid() {
    let dir = op_dir().join("samples");
    let mut seen = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        let v: serde_yaml_ng::Value = serde_yaml_ng::from_str(&text).unwrap();
        let errs = match v["kind"].as_str().unwrap() {
            "NanoVMDeployment" => {
                let d: NanoVMDeployment = serde_yaml_ng::from_value(v).unwrap();
                validate_deployment(&d.spec)
            }
            "NanoVMSnapshot" => {
                let s: NanoVMSnapshot = serde_yaml_ng::from_value(v).unwrap();
                validate_snapshot(&s.spec)
            }
            k => panic!("unexpected kind {k}"),
        };
        assert!(errs.is_empty(), "{}: {errs:?}", path.display());
        seen += 1;
    }
    assert!(seen >= 4);
}

#[test]
fn rbac_covers_managed_resources_and_never_writes_secrets() {
    let text = std::fs::read_to_string(op_dir().join("rbac.yaml")).unwrap();
    let role = serde_yaml_ng::Deserializer::from_str(&text)
        .map(|d| <serde_yaml_ng::Value as serde::Deserialize>::deserialize(d).unwrap())
        .find(|v| v["kind"] == "ClusterRole")
        .expect("ClusterRole");
    let rules = role["rules"].as_sequence().unwrap();
    let verbs_for = |res: &str| -> Vec<String> {
        rules
            .iter()
            .filter(|r| {
                r["resources"]
                    .as_sequence()
                    .unwrap()
                    .iter()
                    .any(|x| x == res)
            })
            .flat_map(|r| r["verbs"].as_sequence().unwrap().iter())
            .map(|v| v.as_str().unwrap().to_string())
            .collect()
    };
    for res in [
        "deployments",
        "services",
        "configmaps",
        "persistentvolumeclaims",
        "horizontalpodautoscalers",
    ] {
        let v = verbs_for(res);
        for need in ["get", "list", "watch", "create", "patch", "delete"] {
            assert!(v.iter().any(|x| x == need), "{res} missing {need}");
        }
    }
    assert_eq!(verbs_for("secrets"), vec!["get"]);
    assert!(verbs_for("nanovmdeployments/status").contains(&"patch".to_string()));
    assert!(verbs_for("nanovmsnapshots/status").contains(&"patch".to_string()));
}
