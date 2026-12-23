//! Custom resource definitions served by the operator (`nanovm.app/v1alpha1`).

use k8s_openapi::api::core::v1::{Affinity, EnvVar, ResourceRequirements, Toleration};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const GROUP: &str = "nanovm.app";

/// A control-plane snapshot that deployments can boot sandboxes from.
#[derive(CustomResource, Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq)]
#[kube(
    group = "nanovm.app",
    version = "v1alpha1",
    kind = "NanoVMSnapshot",
    plural = "nanovmsnapshots",
    shortname = "nvsnap",
    namespaced,
    status = "NanoVMSnapshotStatus",
    printcolumn = r#"{"name":"Snapshot","type":"string","jsonPath":".spec.snapshotId"}"#,
    printcolumn = r#"{"name":"Phase","type":"string","jsonPath":".status.phase"}"#,
    printcolumn = r#"{"name":"Consumers","type":"integer","jsonPath":".status.consumers"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct NanoVMSnapshotSpec {
    /// Control-plane snapshot id exported as `NANOVM_SANDBOX_SNAPSHOT_ID`.
    pub snapshot_id: String,
    /// Durable snapshot store (`file:///abs/path` or `s3://bucket[/prefix]`),
    /// exported as `NANOVM_SNAPSHOT_STORE`. Defaults to the chart-compatible
    /// local store on the state volume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    /// Default warm-pool depth for deployments using this snapshot; a
    /// deployment's own `warmPool.perSnapshot` wins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warm_pool_per_snapshot: Option<u32>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct NanoVMSnapshotStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
    /// `Ready` or `Invalid`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    /// Number of NanoVMDeployments in this namespace referencing the snapshot.
    #[serde(default)]
    pub consumers: i32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<Condition>,
}

/// A control-plane workload: Deployment, Service, ConfigMap, state PVC and
/// optional HPA, wired like the `deploy/helm/nanovm` chart.
#[derive(CustomResource, Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq)]
#[kube(
    group = "nanovm.app",
    version = "v1alpha1",
    kind = "NanoVMDeployment",
    plural = "nanovmdeployments",
    shortname = "nvd",
    namespaced,
    status = "NanoVMDeploymentStatus",
    scale = r#"{"specReplicasPath":".spec.replicas","statusReplicasPath":".status.replicas"}"#,
    printcolumn = r#"{"name":"Backend","type":"string","jsonPath":".spec.backend"}"#,
    printcolumn = r#"{"name":"Phase","type":"string","jsonPath":".status.phase"}"#,
    printcolumn = r#"{"name":"Ready","type":"integer","jsonPath":".status.readyReplicas"}"#,
    printcolumn = r#"{"name":"Restarts","type":"integer","jsonPath":".status.restarts"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct NanoVMDeploymentSpec {
    /// Control-plane image. Must be fully qualified with a registry host; the
    /// operator never falls back to Docker Hub. Defaults to the operator's
    /// `--default-image`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_pull_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub image_pull_secrets: Vec<String>,
    /// `mock` (default) or `fleet` (KVM; explicit opt-in).
    #[serde(default)]
    pub backend: Backend,
    /// Secret holding `NANOVM_API_TOKENS`; rolled when its content changes.
    pub tokens_secret_ref: SecretRef,
    /// Static replica count; ignored while autoscaling owns the scale.
    #[serde(default = "default_replicas")]
    pub replicas: i32,
    #[serde(default)]
    pub kvm: KvmSpec,
    #[serde(default)]
    pub fleet: FleetSpec,
    #[serde(default)]
    pub config: ConfigSpec,
    /// NanoVMSnapshot (same namespace) the sandbox boots from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_ref: Option<String>,
    #[serde(default)]
    pub warm_pool: WarmPoolSpec,
    #[serde(default)]
    pub persistence: PersistenceSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autoscaling: Option<AutoscalingSpec>,
    #[serde(default)]
    pub service: ServiceSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<ResourceRequirements>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub node_selector: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tolerations: Vec<Toleration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affinity: Option<Affinity>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_env: Vec<EnvVar>,
    /// Override the pod's securityContext uid/gid trio. `None`
    /// keeps the operator's compatibility defaults (non-root
    /// 65532 with group 36 for the control-plane state dir).
    /// Supplying this struct with no fields set emits an
    /// EMPTY securityContext — the mode OpenShift needs so SCC
    /// admission can populate the uid-range values. RHEL hosts
    /// where `/dev/kvm` is group 78 would set `fsGroup: 78`
    /// (and optionally `runAsGroup: 78`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pod_security_context: Option<PodSecurityOverride>,
}

/// Narrow subset of Kubernetes PodSecurityContext — only the three
/// fields that control identity. See `pod_security_context` on
/// [`NanoVMDeploymentSpec`] for when to set each.
#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PodSecurityOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_as_user: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_as_group: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fs_group: Option<i64>,
}

fn default_replicas() -> i32 {
    1
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    #[default]
    Mock,
    Fleet,
}

impl Backend {
    pub fn as_str(self) -> &'static str {
        match self {
            Backend::Mock => "mock",
            Backend::Fleet => "fleet",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SecretRef {
    pub name: String,
}

/// Mirrors the chart's `kvm.*` values; exactly one mechanism may be chosen
/// when `backend: fleet`.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct KvmSpec {
    /// Mount the node's `/dev/kvm` via hostPath (fleet backend only).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Request this many `devices.kvm.com/kvm` from a device plugin instead.
    #[serde(default)]
    pub device_plugin_request: u32,
}

impl Default for KvmSpec {
    fn default() -> Self {
        Self {
            enabled: true,
            device_plugin_request: 0,
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FleetSpec {
    /// Acknowledge /dev/kvm nodes, a delegated cgroup tree and a writable
    /// persistent volume exist. Required for `backend: fleet`.
    #[serde(default)]
    pub prerequisites_confirmed: bool,
    #[serde(default = "default_socket_dir")]
    pub socket_dir: String,
    #[serde(default = "default_fleet_snapshot_root")]
    pub snapshot_root: String,
    /// Idle pre-spawned workers (`NANOVM_FLEET_WARM_POOL_SIZE`).
    #[serde(default)]
    pub warm_pool_size: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_limit_mib: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_quota_pct: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cgroup_parent: Option<String>,
    /// Mount a writable cgroup subtree from the host so the in-pod
    /// jailer can `create_dir` under `cgroupParent`. Kubernetes's
    /// default read-only `/sys/fs/cgroup` mount fails every
    /// `nanovm-jailer` worker spawn (`nanovm-jailer::create_dir`
    /// returns EROFS). When `Some`, the operator emits a
    /// `hostPath` Volume + writable VolumeMount; absent, fleet
    /// workloads only work on nodes where the container runtime
    /// has already delegated a writable subtree (e.g. crun +
    /// systemd cgroup v2 with explicit delegation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cgroup_mount: Option<CgroupMountSpec>,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CgroupMountSpec {
    /// Host path to the writable cgroup subtree. Typically
    /// `/sys/fs/cgroup` (full) or the operator's delegated subtree.
    #[serde(default = "default_cgroup_host_path")]
    pub host_path: String,
    /// Where the mount appears inside the container. Defaults to
    /// the host path so the jailer's compiled-in path resolution
    /// works without env overrides.
    #[serde(default = "default_cgroup_host_path")]
    pub mount_path: String,
}

fn default_cgroup_host_path() -> String {
    "/sys/fs/cgroup".into()
}

impl Default for FleetSpec {
    fn default() -> Self {
        Self {
            prerequisites_confirmed: false,
            socket_dir: default_socket_dir(),
            snapshot_root: default_fleet_snapshot_root(),
            warm_pool_size: 0,
            memory_limit_mib: None,
            cpu_quota_pct: None,
            cgroup_parent: None,
            cgroup_mount: None,
        }
    }
}

fn default_socket_dir() -> String {
    "/var/run/nanovm".into()
}

fn default_fleet_snapshot_root() -> String {
    "/var/lib/nanovm/fleet-snapshots".into()
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ConfigSpec {
    #[serde(default = "default_fork_quota")]
    pub fork_quota_per_sec: u32,
    #[serde(default = "default_log_format")]
    pub log_format: String,
    #[serde(default = "default_rust_log")]
    pub rust_log: String,
    /// Snapshot store used when no NanoVMSnapshot supplies one.
    #[serde(default = "default_snapshot_store")]
    pub snapshot_store: String,
}

impl Default for ConfigSpec {
    fn default() -> Self {
        Self {
            fork_quota_per_sec: default_fork_quota(),
            log_format: default_log_format(),
            rust_log: default_rust_log(),
            snapshot_store: default_snapshot_store(),
        }
    }
}

fn default_fork_quota() -> u32 {
    10
}
fn default_log_format() -> String {
    "json".into()
}
fn default_rust_log() -> String {
    "info".into()
}
fn default_snapshot_store() -> String {
    "file:///var/lib/nanovm/snapshots".into()
}

/// Warm-pool intent. Zero disables pre-restore.
#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WarmPoolSpec {
    /// Pre-restored VMs per snapshot (`NANOVM_WARM_POOL_PER_SNAPSHOT`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_snapshot: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PersistenceSpec {
    /// State on a ReadWriteOnce PVC (single writer, restart recovery).
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_pvc_size")]
    pub size: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_claim: Option<String>,
    /// Keep the operator-created PVC when the NanoVMDeployment is deleted
    /// (matches the chart's `helm.sh/resource-policy: keep`).
    #[serde(default = "default_true")]
    pub retain_on_delete: bool,
}

impl Default for PersistenceSpec {
    fn default() -> Self {
        Self {
            enabled: true,
            size: default_pvc_size(),
            storage_class: None,
            existing_claim: None,
            retain_on_delete: true,
        }
    }
}

fn default_pvc_size() -> String {
    "10Gi".into()
}

/// HorizontalPodAutoscaler intent. Replicas are stateless-ephemeral: only
/// allowed with `persistence.enabled: false`.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AutoscalingSpec {
    #[serde(default = "default_min_replicas")]
    pub min_replicas: i32,
    pub max_replicas: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_cpu_utilization_percentage: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_memory_utilization_percentage: Option<i32>,
}

fn default_min_replicas() -> i32 {
    1
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ServiceSpec {
    /// `ClusterIP`, `NodePort` or `LoadBalancer`.
    #[serde(default = "default_service_type", rename = "type")]
    pub type_: String,
    #[serde(default = "default_port")]
    pub port: i32,
}

impl Default for ServiceSpec {
    fn default() -> Self {
        Self {
            type_: default_service_type(),
            port: default_port(),
        }
    }
}

fn default_service_type() -> String {
    "ClusterIP".into()
}
fn default_port() -> i32 {
    8080
}

/// Snapshot facts the workload was last rendered with, kept so an in-use
/// deployment keeps running if the NanoVMSnapshot is deleted.
#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedSnapshot {
    pub name: String,
    pub snapshot_id: String,
    pub store: Option<String>,
    pub warm_pool_per_snapshot: Option<u32>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct NanoVMDeploymentStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
    /// `Pending`, `Progressing`, `Ready`, `Recovering`, `Degraded`, `Invalid`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(default)]
    pub replicas: i32,
    #[serde(default)]
    pub ready_replicas: i32,
    /// Sum of container restarts across pods; drives the `Recovering` phase.
    #[serde(default)]
    pub restarts: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_snapshot: Option<ResolvedSnapshot>,
    /// Warm-pool depth actually rendered into the workload.
    #[serde(default)]
    pub warm_pool_per_snapshot: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<Condition>,
}
