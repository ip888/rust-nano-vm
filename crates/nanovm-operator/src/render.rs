//! Pure rendering of the desired child objects. Env names, volume layout,
//! probes and security context match `deploy/helm/nanovm` so an operator
//! managed workload behaves like a chart release.

use crate::crd::{Backend, NanoVMDeployment, ResolvedSnapshot};
use k8s_openapi::api::apps::v1::{
    Deployment, DeploymentSpec, DeploymentStrategy, RollingUpdateDeployment,
};
use k8s_openapi::api::autoscaling::v2::{
    CrossVersionObjectReference, HorizontalPodAutoscaler, HorizontalPodAutoscalerSpec, MetricSpec,
    MetricTarget, ResourceMetricSource,
};
use k8s_openapi::api::core::v1::{
    Capabilities, ConfigMap, ConfigMapEnvSource, Container, ContainerPort, EmptyDirVolumeSource,
    EnvFromSource, HTTPGetAction, HostPathVolumeSource, LocalObjectReference,
    PersistentVolumeClaim, PersistentVolumeClaimSpec, PersistentVolumeClaimVolumeSource,
    PodSecurityContext, PodSpec, PodTemplateSpec, Probe, SeccompProfile, SecretEnvSource,
    SecurityContext, Service, ServicePort, ServiceSpec, Volume, VolumeMount,
    VolumeResourceRequirements,
};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, ObjectMeta, OwnerReference};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kube::{Resource, ResourceExt};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub const MANAGER: &str = "nanovm-operator";
pub const STATE_DIR: &str = "/var/lib/nanovm";
pub const KVM_RESOURCE: &str = "devices.kvm.com/kvm";
pub const DEFAULT_IMAGE_REPOSITORY: &str = "ghcr.io/ip888/nanovm-control-plane-kvm";

#[derive(Clone, Debug)]
pub struct RenderOptions {
    /// Image used when a NanoVMDeployment sets none.
    pub default_image: String,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            default_image: format!("{DEFAULT_IMAGE_REPOSITORY}:{}", env!("CARGO_PKG_VERSION")),
        }
    }
}

#[derive(Debug)]
pub struct RenderInput<'a> {
    pub nvd: &'a NanoVMDeployment,
    pub snapshot: Option<&'a ResolvedSnapshot>,
    /// Digest of the tokens Secret data; rolls pods when it changes.
    pub tokens_digest: &'a str,
    pub opts: &'a RenderOptions,
}

#[derive(Clone, Debug)]
pub struct Desired {
    pub config_map: ConfigMap,
    pub service: Service,
    pub deployment: Deployment,
    /// `None` when persistence is off or an existing claim is used.
    pub pvc: Option<PersistentVolumeClaim>,
    /// `None` clears any HPA left from earlier specs.
    pub hpa: Option<HorizontalPodAutoscaler>,
    pub warm_pool_per_snapshot: u32,
}

pub fn config_map_name(name: &str) -> String {
    format!("{name}-config")
}
pub fn claim_name(nvd: &NanoVMDeployment) -> String {
    nvd.spec
        .persistence
        .existing_claim
        .clone()
        .unwrap_or_else(|| format!("{}-state", nvd.name_unchecked()))
}

pub fn selector_labels(name: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("app.kubernetes.io/name".into(), "nanovm".into()),
        ("app.kubernetes.io/instance".into(), name.into()),
    ])
}

fn labels(name: &str) -> BTreeMap<String, String> {
    let mut l = selector_labels(name);
    l.insert("app.kubernetes.io/managed-by".into(), MANAGER.into());
    l.insert("app.kubernetes.io/component".into(), "control-plane".into());
    l
}

pub fn digest(parts: impl IntoIterator<Item = (String, Vec<u8>)>) -> String {
    let mut h = Sha256::new();
    for (k, v) in parts {
        h.update(k.as_bytes());
        h.update([0]);
        h.update(&v);
        h.update([0]);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Compose the pod's securityContext. By default (CRD field absent)
/// emit the compatibility trio that works with `gcr.io/distroless/cc`
/// base images + the control-plane's `/var/lib/nanovm` state dir
/// (group 36). When `pod_security_context` is set on the spec:
///
///   * Supplied uid/gid fields override the defaults.
///   * Fields left `None` by the CRD DO NOT fall back to the defaults;
///     they are simply omitted from the rendered securityContext.
///     This is the OpenShift-compatible mode: SCC admission then
///     populates each unset identity from the namespace's uid-range
///     annotation.
///   * `runAsNonRoot: true` stays set unconditionally — `runAsNonRoot:
///     false` is a privilege escalation and the operator never emits
///     a pod that opts out of the check.
fn pod_security_context(spec: &crate::crd::NanoVMDeploymentSpec) -> PodSecurityContext {
    let base = PodSecurityContext {
        run_as_non_root: Some(true),
        ..Default::default()
    };
    match &spec.pod_security_context {
        None => PodSecurityContext {
            run_as_user: Some(65532),
            run_as_group: Some(36),
            fs_group: Some(36),
            ..base
        },
        Some(ov) => PodSecurityContext {
            run_as_user: ov.run_as_user,
            run_as_group: ov.run_as_group,
            fs_group: ov.fs_group,
            ..base
        },
    }
}

fn meta(nvd: &NanoVMDeployment, name: String, owned: bool) -> ObjectMeta {
    ObjectMeta {
        name: Some(name),
        namespace: nvd.metadata.namespace.clone(),
        labels: Some(labels(&nvd.name_unchecked())),
        owner_references: owned
            .then(|| {
                nvd.controller_owner_ref(&())
                    .map(|o: OwnerReference| vec![o])
            })
            .flatten(),
        ..Default::default()
    }
}

fn env_data(input: &RenderInput<'_>) -> BTreeMap<String, String> {
    let spec = &input.nvd.spec;
    let fleet = spec.backend == Backend::Fleet;
    let mut d = BTreeMap::new();
    let mut put = |k: &str, v: String| {
        d.insert(k.to_string(), v);
    };
    put("RUST_LOG", spec.config.rust_log.clone());
    put("NANOVM_LOG_FORMAT", spec.config.log_format.clone());
    put("NANOVM_CONTROL_PLANE_ADDR", "0.0.0.0:8080".into());
    put(
        "NANOVM_FORK_RPS",
        spec.config.fork_quota_per_sec.to_string(),
    );
    put("NANOVM_BACKEND", spec.backend.as_str().into());
    put(
        "NANOVM_BACKEND_LABEL",
        if fleet { "kvm-fleet" } else { "mock" }.into(),
    );
    put("NANOVM_AUDIT_LOG", format!("{STATE_DIR}/audit/audit.jsonl"));
    put(
        "NANOVM_TOKEN_STORE_PATH",
        format!("{STATE_DIR}/tokens.json"),
    );
    put(
        "NANOVM_OWNERSHIP_STORE",
        format!("{STATE_DIR}/ownership.sqlite"),
    );
    put(
        "NANOVM_RECOVERY_STATE_PATH",
        format!("{STATE_DIR}/recovery-state.json"),
    );
    let store = input
        .snapshot
        .and_then(|s| s.store.clone())
        .unwrap_or_else(|| spec.config.snapshot_store.clone());
    put("NANOVM_SNAPSHOT_STORE", store);
    if let Some(s) = input.snapshot {
        put("NANOVM_SANDBOX_SNAPSHOT_ID", s.snapshot_id.clone());
    }
    let warm = effective_warm_pool(input);
    if warm > 0 {
        put("NANOVM_WARM_POOL_PER_SNAPSHOT", warm.to_string());
    }
    if fleet {
        let f = &spec.fleet;
        put(
            "NANOVM_FLEET_JAILER_BINARY",
            "/usr/local/bin/nanovm-jailer".into(),
        );
        put(
            "NANOVM_FLEET_VMM_CHILD_BINARY",
            "/usr/local/bin/nanovm-vmm-child".into(),
        );
        put("NANOVM_FLEET_SOCKET_DIR", f.socket_dir.clone());
        put("NANOVM_FLEET_SNAPSHOT_ROOT", f.snapshot_root.clone());
        put("NANOVM_FLEET_WARM_POOL_SIZE", f.warm_pool_size.to_string());
        if let Some(v) = f.memory_limit_mib {
            put("NANOVM_FLEET_MEMORY_LIMIT_MIB", v.to_string());
        }
        if let Some(v) = f.cpu_quota_pct {
            put("NANOVM_FLEET_CPU_QUOTA_PCT", v.to_string());
        }
        if let Some(v) = &f.cgroup_parent {
            put("NANOVM_FLEET_CGROUP_PARENT", v.clone());
        }
    }
    d
}

fn effective_warm_pool(input: &RenderInput<'_>) -> u32 {
    input
        .nvd
        .spec
        .warm_pool
        .per_snapshot
        .or(input.snapshot.and_then(|s| s.warm_pool_per_snapshot))
        .unwrap_or(0)
}

fn http_probe(path: &str, period: i32, timeout: Option<i32>, failures: i32) -> Probe {
    Probe {
        http_get: Some(HTTPGetAction {
            path: Some(path.into()),
            port: IntOrString::String("http".into()),
            ..Default::default()
        }),
        period_seconds: Some(period),
        timeout_seconds: timeout,
        failure_threshold: Some(failures),
        ..Default::default()
    }
}

pub fn render(input: &RenderInput<'_>) -> Desired {
    let nvd = input.nvd;
    let spec = &nvd.spec;
    let name = nvd.name_unchecked();
    let fleet = spec.backend == Backend::Fleet;
    let host_kvm = fleet && spec.kvm.enabled;
    let plugin_kvm = fleet && spec.kvm.device_plugin_request > 0;
    let autoscaled = spec.autoscaling.is_some();

    let data = env_data(input);
    let config_digest = digest(
        data.iter()
            .map(|(k, v)| (k.clone(), v.clone().into_bytes())),
    );
    let config_map = ConfigMap {
        metadata: meta(nvd, config_map_name(&name), true),
        data: Some(data),
        ..Default::default()
    };

    // Pin a client to one replica whenever the workload has more than
    // one. Each replica owns its own per-pod ownership + resource
    // state, so a follow-up request routed round-robin to a different
    // pod can't find the VM/snapshot the first call created and 404s.
    // Autoscaled deployments default to `min_replicas` (>=1), so pin
    // them unconditionally. Statically-replicated deployments pin only
    // when they actually run multi-replica — a single replica needs no
    // affinity and leaves load balancers more freedom.
    let needs_affinity = autoscaled || spec.replicas > 1;
    let service = Service {
        metadata: meta(nvd, name.clone(), true),
        spec: Some(ServiceSpec {
            type_: Some(spec.service.type_.clone()),
            ports: Some(vec![ServicePort {
                name: Some("http".into()),
                port: spec.service.port,
                target_port: Some(IntOrString::String("http".into())),
                protocol: Some("TCP".into()),
                ..Default::default()
            }]),
            selector: Some(selector_labels(&name)),
            session_affinity: needs_affinity.then(|| "ClientIP".into()),
            ..Default::default()
        }),
        ..Default::default()
    };

    let mut resources = spec.resources.clone().unwrap_or_default();
    if plugin_kvm {
        let q = Quantity(spec.kvm.device_plugin_request.to_string());
        for m in [&mut resources.limits, &mut resources.requests] {
            m.get_or_insert_with(BTreeMap::new)
                .insert(KVM_RESOURCE.into(), q.clone());
        }
    }

    let mut mounts = vec![
        VolumeMount {
            name: "state".into(),
            mount_path: STATE_DIR.into(),
            ..Default::default()
        },
        VolumeMount {
            name: "tmp".into(),
            mount_path: "/tmp".into(),
            ..Default::default()
        },
    ];
    let mut volumes = vec![
        Volume {
            name: "state".into(),
            persistent_volume_claim: spec.persistence.enabled.then(|| {
                PersistentVolumeClaimVolumeSource {
                    claim_name: claim_name(nvd),
                    ..Default::default()
                }
            }),
            empty_dir: (!spec.persistence.enabled).then(EmptyDirVolumeSource::default),
            ..Default::default()
        },
        Volume {
            name: "tmp".into(),
            empty_dir: Some(EmptyDirVolumeSource::default()),
            ..Default::default()
        },
    ];
    if host_kvm {
        mounts.push(VolumeMount {
            name: "dev-kvm".into(),
            mount_path: "/dev/kvm".into(),
            ..Default::default()
        });
        volumes.push(Volume {
            name: "dev-kvm".into(),
            host_path: Some(HostPathVolumeSource {
                path: "/dev/kvm".into(),
                type_: Some("CharDevice".into()),
            }),
            ..Default::default()
        });
    }
    if fleet {
        mounts.push(VolumeMount {
            name: "fleet-sockets".into(),
            mount_path: spec.fleet.socket_dir.clone(),
            ..Default::default()
        });
        volumes.push(Volume {
            name: "fleet-sockets".into(),
            empty_dir: Some(EmptyDirVolumeSource::default()),
            ..Default::default()
        });
        // Optional writable cgroup subtree mount. The in-pod
        // jailer `create_dir`s under `cgroupParent`; the default
        // Kubernetes `/sys/fs/cgroup` mount is read-only (`EROFS`).
        // Only emit when the operator spec opts in — cgroup
        // delegation is a sharp tool, and a container runtime
        // that already delegates (crun + systemd cgroup v2) needs
        // no extra mount. `type: Directory` makes kubelet fail the
        // pod early if the node path is missing.
        if let Some(cg) = &spec.fleet.cgroup_mount {
            mounts.push(VolumeMount {
                name: "fleet-cgroup".into(),
                mount_path: cg.mount_path.clone(),
                ..Default::default()
            });
            volumes.push(Volume {
                name: "fleet-cgroup".into(),
                host_path: Some(HostPathVolumeSource {
                    path: cg.host_path.clone(),
                    type_: Some("Directory".into()),
                }),
                ..Default::default()
            });
        }
    }

    let image = spec
        .image
        .clone()
        .unwrap_or_else(|| input.opts.default_image.clone());
    let container = Container {
        name: "control-plane".into(),
        image: Some(image),
        image_pull_policy: spec.image_pull_policy.clone(),
        security_context: Some(SecurityContext {
            allow_privilege_escalation: Some(false),
            capabilities: Some(Capabilities {
                drop: Some(vec!["ALL".into()]),
                ..Default::default()
            }),
            read_only_root_filesystem: Some(true),
            seccomp_profile: Some(SeccompProfile {
                type_: "RuntimeDefault".into(),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ports: Some(vec![ContainerPort {
            name: Some("http".into()),
            container_port: 8080,
            protocol: Some("TCP".into()),
            ..Default::default()
        }]),
        env: (!spec.extra_env.is_empty()).then(|| spec.extra_env.clone()),
        env_from: Some(vec![
            EnvFromSource {
                config_map_ref: Some(ConfigMapEnvSource {
                    name: config_map_name(&name),
                    optional: Some(false),
                }),
                ..Default::default()
            },
            EnvFromSource {
                secret_ref: Some(SecretEnvSource {
                    name: spec.tokens_secret_ref.name.clone(),
                    optional: Some(false),
                }),
                ..Default::default()
            },
        ]),
        resources: Some(resources),
        volume_mounts: Some(mounts),
        startup_probe: Some(http_probe("/healthz", 2, None, 60)),
        liveness_probe: Some(http_probe("/healthz", 10, Some(3), 3)),
        readiness_probe: Some(http_probe("/readyz", 5, Some(3), 2)),
        ..Default::default()
    };

    let pod_labels = selector_labels(&name);
    let strategy = if spec.persistence.enabled {
        // Single writer on a ReadWriteOnce volume: never overlap pods.
        DeploymentStrategy {
            type_: Some("Recreate".into()),
            ..Default::default()
        }
    } else {
        DeploymentStrategy {
            type_: Some("RollingUpdate".into()),
            rolling_update: Some(RollingUpdateDeployment {
                max_surge: Some(IntOrString::Int(1)),
                max_unavailable: Some(IntOrString::Int(0)),
            }),
        }
    };
    let deployment = Deployment {
        metadata: meta(nvd, name.clone(), true),
        spec: Some(DeploymentSpec {
            replicas: (!autoscaled).then_some(spec.replicas),
            strategy: Some(strategy),
            selector: LabelSelector {
                match_labels: Some(pod_labels.clone()),
                ..Default::default()
            },
            template: PodTemplateSpec {
                metadata: Some(ObjectMeta {
                    labels: Some(pod_labels),
                    annotations: Some(BTreeMap::from([
                        ("checksum/config".into(), config_digest),
                        ("checksum/tokens-secret".into(), input.tokens_digest.into()),
                    ])),
                    ..Default::default()
                }),
                spec: Some(PodSpec {
                    automount_service_account_token: Some(false),
                    termination_grace_period_seconds: Some(30),
                    security_context: Some(pod_security_context(spec)),
                    node_selector: (!spec.node_selector.is_empty())
                        .then(|| spec.node_selector.clone()),
                    tolerations: (!spec.tolerations.is_empty()).then(|| spec.tolerations.clone()),
                    affinity: spec.affinity.clone(),
                    image_pull_secrets: (!spec.image_pull_secrets.is_empty()).then(|| {
                        spec.image_pull_secrets
                            .iter()
                            .map(|n| LocalObjectReference { name: n.clone() })
                            .collect()
                    }),
                    containers: vec![container],
                    volumes: Some(volumes),
                    ..Default::default()
                }),
            },
            ..Default::default()
        }),
        ..Default::default()
    };

    let pvc = (spec.persistence.enabled && spec.persistence.existing_claim.is_none()).then(|| {
        let mut m = meta(nvd, claim_name(nvd), !spec.persistence.retain_on_delete);
        if spec.persistence.retain_on_delete {
            m.annotations = Some(BTreeMap::from([(
                "nanovm.app/retain-on-delete".into(),
                "true".into(),
            )]));
        }
        PersistentVolumeClaim {
            metadata: m,
            spec: Some(PersistentVolumeClaimSpec {
                access_modes: Some(vec!["ReadWriteOnce".into()]),
                storage_class_name: spec.persistence.storage_class.clone(),
                resources: Some(VolumeResourceRequirements {
                    requests: Some(BTreeMap::from([(
                        "storage".into(),
                        Quantity(spec.persistence.size.clone()),
                    )])),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        }
    });

    let hpa = spec.autoscaling.as_ref().map(|a| {
        let metric = |res: &str, pct: i32| MetricSpec {
            type_: "Resource".into(),
            resource: Some(ResourceMetricSource {
                name: res.into(),
                target: MetricTarget {
                    type_: "Utilization".into(),
                    average_utilization: Some(pct),
                    ..Default::default()
                },
            }),
            ..Default::default()
        };
        let mut metrics = Vec::new();
        if let Some(p) = a.target_cpu_utilization_percentage {
            metrics.push(metric("cpu", p));
        }
        if let Some(p) = a.target_memory_utilization_percentage {
            metrics.push(metric("memory", p));
        }
        HorizontalPodAutoscaler {
            metadata: meta(nvd, name.clone(), true),
            spec: Some(HorizontalPodAutoscalerSpec {
                scale_target_ref: CrossVersionObjectReference {
                    api_version: Some("apps/v1".into()),
                    kind: "Deployment".into(),
                    name: name.clone(),
                },
                min_replicas: Some(a.min_replicas),
                max_replicas: a.max_replicas,
                metrics: Some(metrics),
                ..Default::default()
            }),
            ..Default::default()
        }
    });

    Desired {
        config_map,
        service,
        deployment,
        pvc,
        hpa,
        warm_pool_per_snapshot: effective_warm_pool(input),
    }
}
