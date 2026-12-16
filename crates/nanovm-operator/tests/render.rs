//! Rendering parity with the Helm chart and operator-specific rules.

use nanovm_operator::crd::NanoVMDeployment;
use nanovm_operator::render::{render, RenderInput, RenderOptions};
use nanovm_operator::validate::{image_has_registry, validate_deployment};
use serde_json::{json, Value};

fn nvd(spec: Value) -> NanoVMDeployment {
    let mut d = NanoVMDeployment::new("app", serde_json::from_value(spec).unwrap());
    d.metadata.namespace = Some("ns".into());
    d.metadata.uid = Some("u".into());
    d
}

fn fleet() -> Value {
    json!({"image": "r.io/cp:1", "tokensSecretRef": {"name": "t"}, "backend": "fleet",
        "fleet": {"prerequisitesConfirmed": true, "warmPoolSize": 4}})
}

#[test]
fn registry_rule_rejects_docker_hub_fallback() {
    assert!(!image_has_registry("nanovm/cp:1"));
    assert!(!image_has_registry("nginx"));
    assert!(image_has_registry("ghcr.io/ip888/x:1"));
    assert!(image_has_registry("localhost/x"));
    assert!(image_has_registry("reg:5000/x@sha256:abc"));
}

#[test]
fn fleet_renders_kvm_mount_env_and_recreate_with_pvc() {
    let d = nvd(fleet());
    assert!(validate_deployment(&d.spec).is_empty());
    let opts = RenderOptions::default();
    let out = render(&RenderInput {
        nvd: &d,
        snapshot: None,
        tokens_digest: "x",
        opts: &opts,
    });
    let cm = out.config_map.data.unwrap();
    assert_eq!(cm["NANOVM_BACKEND"], "fleet");
    assert_eq!(cm["NANOVM_FLEET_WARM_POOL_SIZE"], "4");
    let spec = out.deployment.spec.unwrap();
    assert_eq!(spec.strategy.unwrap().type_.as_deref(), Some("Recreate"));
    let vols = spec.template.spec.unwrap().volumes.unwrap();
    assert!(vols
        .iter()
        .any(|v| v.host_path.as_ref().is_some_and(|h| h.path == "/dev/kvm")));
    let pvc = out.pvc.unwrap();
    assert!(
        pvc.metadata.owner_references.is_none(),
        "retainOnDelete keeps the claim"
    );
}

#[test]
fn rules_mirror_helm_validation() {
    let mut s = fleet();
    s["fleet"]["prerequisitesConfirmed"] = json!(false);
    assert!(!validate_deployment(&nvd(s).spec).is_empty());

    let mut s = fleet();
    s["kvm"] = json!({"enabled": true, "devicePluginRequest": 1});
    assert!(!validate_deployment(&nvd(s).spec).is_empty());

    let mut s = fleet();
    s["replicas"] = json!(2);
    assert!(
        !validate_deployment(&nvd(s).spec).is_empty(),
        "persistence is single-writer"
    );

    let s = json!({"image": "r.io/cp:1", "tokensSecretRef": {"name": "t"}, "warmPool": {"perSnapshot": 1}});
    assert!(
        !validate_deployment(&nvd(s).spec).is_empty(),
        "warm pool needs snapshotRef"
    );

    let s = json!({"image": "r.io/cp:1", "tokensSecretRef": {"name": "t"},
        "autoscaling": {"minReplicas": 1, "maxReplicas": 3, "targetCpuUtilizationPercentage": 50}});
    assert!(
        !validate_deployment(&nvd(s).spec).is_empty(),
        "autoscaling needs persistence off"
    );
}
