//! Envtest-equivalent: the real reconcilers driven against an in-memory API.

use nanovm_operator::crd::{NanoVMDeployment, NanoVMDeploymentStatus, NanoVMSnapshot};
use nanovm_operator::reconcile::{reconcile_deployment, reconcile_snapshot};
use nanovm_operator::render::RenderOptions;
use nanovm_operator::testing::FakeCluster;
use serde_json::{json, Value};

const NS: &str = "demo";

fn nvd(spec: Value, status: Option<NanoVMDeploymentStatus>) -> NanoVMDeployment {
    let mut d = NanoVMDeployment::new("app", serde_json::from_value(spec).expect("spec"));
    d.metadata.namespace = Some(NS.into());
    d.metadata.generation = Some(1);
    d.metadata.uid = Some("uid-1".into());
    d.status = status;
    d
}

fn snap(id: &str, warm: Option<u32>) -> NanoVMSnapshot {
    let mut s = NanoVMSnapshot::new(
        "java",
        serde_json::from_value(json!({"snapshotId": id, "warmPoolPerSnapshot": warm})).unwrap(),
    );
    s.metadata.namespace = Some(NS.into());
    s
}

fn mock_spec() -> Value {
    json!({"image": "registry.example.com/nanovm/cp:1", "tokensSecretRef": {"name": "tokens"}})
}

fn cond(c: &FakeCluster, t: &str) -> Option<bool> {
    c.deployment_status(NS, "app")?
        .conditions
        .iter()
        .find(|x| x.type_ == t)
        .map(|x| x.status == "True")
}

fn env_of(c: &FakeCluster, k: &str) -> Option<String> {
    c.applied(NS, "app")?.config_map.data?.get(k).cloned()
}

fn phase(c: &FakeCluster) -> Option<String> {
    c.deployment_status(NS, "app")?.phase
}

#[tokio::test]
async fn create_progresses_then_becomes_ready() {
    let c = FakeCluster::default();
    let o = RenderOptions::default();
    c.put_secret(NS, "tokens", "d1");
    reconcile_deployment(&c, &nvd(mock_spec(), None), &o)
        .await
        .unwrap();
    assert_eq!(phase(&c).as_deref(), Some("Progressing"));
    assert_eq!(cond(&c, "Accepted"), Some(true));
    c.make_ready(NS, "app");
    let st = c.deployment_status(NS, "app");
    reconcile_deployment(&c, &nvd(mock_spec(), st), &o)
        .await
        .unwrap();
    assert_eq!(phase(&c).as_deref(), Some("Ready"));
    assert_eq!(cond(&c, "Ready"), Some(true));
}

#[tokio::test]
async fn status_is_idempotent() {
    let c = FakeCluster::default();
    let o = RenderOptions::default();
    c.put_secret(NS, "tokens", "d1");
    reconcile_deployment(&c, &nvd(mock_spec(), None), &o)
        .await
        .unwrap();
    c.make_ready(NS, "app");
    let st = c.deployment_status(NS, "app");
    reconcile_deployment(&c, &nvd(mock_spec(), st), &o)
        .await
        .unwrap();
    let st = c.deployment_status(NS, "app");
    let writes = c.state.lock().unwrap().status_writes;
    reconcile_deployment(&c, &nvd(mock_spec(), st), &o)
        .await
        .unwrap();
    assert_eq!(c.state.lock().unwrap().status_writes, writes);
}

#[tokio::test]
async fn missing_tokens_secret_holds_without_creating_workload() {
    let c = FakeCluster::default();
    reconcile_deployment(&c, &nvd(mock_spec(), None), &RenderOptions::default())
        .await
        .unwrap();
    assert!(c.applied(NS, "app").is_none());
    assert_eq!(phase(&c).as_deref(), Some("Pending"));
}

#[tokio::test]
async fn secret_rotation_rolls_pod_template() {
    let c = FakeCluster::default();
    let o = RenderOptions::default();
    c.put_secret(NS, "tokens", "d1");
    reconcile_deployment(&c, &nvd(mock_spec(), None), &o)
        .await
        .unwrap();
    let ann = |c: &FakeCluster| {
        c.applied(NS, "app")
            .unwrap()
            .deployment
            .spec
            .unwrap()
            .template
            .metadata
            .unwrap()
            .annotations
            .unwrap()["checksum/tokens-secret"]
            .clone()
    };
    let before = ann(&c);
    c.put_secret(NS, "tokens", "d2");
    reconcile_deployment(&c, &nvd(mock_spec(), None), &o)
        .await
        .unwrap();
    assert_ne!(before, ann(&c));
}

#[tokio::test]
async fn invalid_spec_is_reported_and_not_applied() {
    let c = FakeCluster::default();
    let o = RenderOptions::default();
    c.put_secret(NS, "tokens", "d1");
    let bad = json!({"image": "nanovm/cp:1", "tokensSecretRef": {"name": "tokens"}});
    let out = reconcile_deployment(&c, &nvd(bad, None), &o).await.unwrap();
    assert!(out.is_none());
    assert!(c.applied(NS, "app").is_none());
    assert_eq!(phase(&c).as_deref(), Some("Invalid"));
    assert_eq!(cond(&c, "Accepted"), Some(false));
}

#[tokio::test]
async fn fleet_requires_confirmation_and_kvm_stays_opt_in() {
    let c = FakeCluster::default();
    let o = RenderOptions::default();
    c.put_secret(NS, "tokens", "d1");
    reconcile_deployment(&c, &nvd(mock_spec(), None), &o)
        .await
        .unwrap();
    let pod = c
        .applied(NS, "app")
        .unwrap()
        .deployment
        .spec
        .unwrap()
        .template
        .spec
        .unwrap();
    assert!(pod
        .volumes
        .unwrap_or_default()
        .iter()
        .all(|v| v.host_path.is_none()));
    assert_eq!(env_of(&c, "NANOVM_BACKEND").as_deref(), Some("mock"));

    let unconfirmed = json!({"image": "r.io/cp:1", "tokensSecretRef": {"name": "tokens"},
        "backend": "fleet", "persistence": {"enabled": true}});
    reconcile_deployment(&c, &nvd(unconfirmed, None), &o)
        .await
        .unwrap();
    assert_eq!(phase(&c).as_deref(), Some("Invalid"));
}

#[tokio::test]
async fn warm_pool_comes_from_deployment_then_snapshot() {
    let c = FakeCluster::default();
    let o = RenderOptions::default();
    c.put_secret(NS, "tokens", "d1");
    c.put_snapshot(NS, snap("1", Some(3)));
    let spec =
        json!({"image": "r.io/cp:1", "tokensSecretRef": {"name": "tokens"}, "snapshotRef": "java"});
    reconcile_deployment(&c, &nvd(spec, None), &o)
        .await
        .unwrap();
    assert_eq!(
        env_of(&c, "NANOVM_SANDBOX_SNAPSHOT_ID").as_deref(),
        Some("1")
    );
    assert_eq!(
        env_of(&c, "NANOVM_WARM_POOL_PER_SNAPSHOT").as_deref(),
        Some("3")
    );

    let spec = json!({"image": "r.io/cp:1", "tokensSecretRef": {"name": "tokens"}, "snapshotRef": "java",
        "warmPool": {"perSnapshot": 5}});
    reconcile_deployment(&c, &nvd(spec, None), &o)
        .await
        .unwrap();
    assert_eq!(
        env_of(&c, "NANOVM_WARM_POOL_PER_SNAPSHOT").as_deref(),
        Some("5")
    );
}

#[tokio::test]
async fn missing_snapshot_holds_then_keeps_last_good_and_degrades() {
    let c = FakeCluster::default();
    let o = RenderOptions::default();
    c.put_secret(NS, "tokens", "d1");
    let spec =
        json!({"image": "r.io/cp:1", "tokensSecretRef": {"name": "tokens"}, "snapshotRef": "java"});
    reconcile_deployment(&c, &nvd(spec.clone(), None), &o)
        .await
        .unwrap();
    assert!(c.applied(NS, "app").is_none());

    c.put_snapshot(NS, snap("1", None));
    reconcile_deployment(&c, &nvd(spec.clone(), None), &o)
        .await
        .unwrap();
    c.make_ready(NS, "app");
    let st = c.deployment_status(NS, "app");
    reconcile_deployment(&c, &nvd(spec.clone(), st), &o)
        .await
        .unwrap();
    assert_eq!(phase(&c).as_deref(), Some("Ready"));

    c.remove_snapshot(NS, "java");
    let st = c.deployment_status(NS, "app");
    reconcile_deployment(&c, &nvd(spec, st), &o).await.unwrap();
    assert_eq!(phase(&c).as_deref(), Some("Degraded"));
    assert_eq!(
        env_of(&c, "NANOVM_SANDBOX_SNAPSHOT_ID").as_deref(),
        Some("1")
    );
}

#[tokio::test]
async fn crash_reports_recovering_then_ready_again() {
    let c = FakeCluster::default();
    let o = RenderOptions::default();
    c.put_secret(NS, "tokens", "d1");
    reconcile_deployment(&c, &nvd(mock_spec(), None), &o)
        .await
        .unwrap();
    c.make_ready(NS, "app");
    let st = c.deployment_status(NS, "app");
    reconcile_deployment(&c, &nvd(mock_spec(), st), &o)
        .await
        .unwrap();

    c.crash(NS, "app");
    let st = c.deployment_status(NS, "app");
    reconcile_deployment(&c, &nvd(mock_spec(), st), &o)
        .await
        .unwrap();
    assert_eq!(phase(&c).as_deref(), Some("Recovering"));
    assert_eq!(cond(&c, "Recovering"), Some(true));

    c.make_ready(NS, "app");
    let st = c.deployment_status(NS, "app");
    reconcile_deployment(&c, &nvd(mock_spec(), st), &o)
        .await
        .unwrap();
    assert_eq!(phase(&c).as_deref(), Some("Ready"));
    assert_eq!(cond(&c, "Recovering"), Some(false));
}

#[tokio::test]
async fn autoscaling_omits_replicas_and_removing_it_clears_hpa() {
    let c = FakeCluster::default();
    let o = RenderOptions::default();
    c.put_secret(NS, "tokens", "d1");
    let auto = json!({"image": "r.io/cp:1", "tokensSecretRef": {"name": "tokens"},
        "persistence": {"enabled": false},
        // Resource requests mirror what the HPA needs for cpu-utilization
        // metrics; validate.rs refuses autoscaling specs without them
        // because the HPA silently fails to scale otherwise.
        "resources": {"requests": {"cpu": "100m", "memory": "256Mi"}},
        "autoscaling": {"minReplicas": 2, "maxReplicas": 5, "targetCpuUtilizationPercentage": 70}});
    reconcile_deployment(&c, &nvd(auto, None), &o)
        .await
        .unwrap();
    let d = c.applied(NS, "app").unwrap();
    assert!(d.deployment.spec.unwrap().replicas.is_none());
    let hpa = d.hpa.unwrap().spec.unwrap();
    assert_eq!((hpa.min_replicas, hpa.max_replicas), (Some(2), 5));

    let mut plain = mock_spec();
    plain["persistence"] = json!({"enabled": false});
    reconcile_deployment(&c, &nvd(plain, None), &o)
        .await
        .unwrap();
    let d = c.applied(NS, "app").unwrap();
    assert!(d.hpa.is_none());
    assert_eq!(d.deployment.spec.unwrap().replicas, Some(1));
}

#[tokio::test]
async fn snapshot_status_tracks_consumers() {
    let c = FakeCluster::default();
    let s = snap("1", None);
    reconcile_snapshot(&c, &s).await.unwrap();
    let st = c.snapshot_status(NS, "java").unwrap();
    assert_eq!(st.phase.as_deref(), Some("Ready"));
    assert_eq!(st.consumers, 0);
    c.set_consumers(NS, "java", &["a", "b"]);
    reconcile_snapshot(&c, &s).await.unwrap();
    assert_eq!(c.snapshot_status(NS, "java").unwrap().consumers, 2);
}
