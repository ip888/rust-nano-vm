# Operator guide

!!! warning "Unreleased"
    The Kubernetes operator is merged on `main` (Stage 8) but is **not
    in a tagged release yet**. The latest tag is `v0.0.3`; the operator
    will ship in a later tag. Until then, install from `main` or wait
    for the next release.

`nanovm-operator` (`crates/nanovm-operator`, Rust / kube-rs) reconciles
two custom resources in group `nanovm.app/v1alpha1` into the same
workload the Helm chart (`deploy/helm/nanovm`) renders. The chart stays
the simplest install; the operator adds a declarative API, snapshot
references, warm-pool intent, autoscaling and status reporting.

Rust was chosen over Go because the workspace, toolchain pin and CI are
Rust; reconciliation is separated from the API client (`Cluster` trait)
so the full control loop is tested against an in-memory API server.

## Resources

### `NanoVMSnapshot` (short name `nvsnap`)

| Field | Meaning |
|---|---|
| `spec.snapshotId` | Control-plane snapshot id (`NANOVM_SANDBOX_SNAPSHOT_ID`) |
| `spec.store` | `file:///…` or `s3://…` (`NANOVM_SNAPSHOT_STORE`) |
| `spec.warmPoolPerSnapshot` | Default warm-pool depth for consumers |

Status: `phase` (`Ready` / `Invalid`), `consumers`, conditions `Ready`,
`InUse`.

### `NanoVMDeployment` (short name `nvd`, with a scale subresource)

Key fields: `image` (must name a registry host), `backend` (`mock`
default, `fleet`), `tokensSecretRef`, `replicas`, `kvm`, `fleet`,
`config`, `snapshotRef`, `warmPool.perSnapshot`, `persistence`,
`autoscaling`, `service`, `resources`, `nodeSelector`, `tolerations`,
`affinity`, `extraEnv`. Run `kubectl explain nanovmdeployment.spec`
once the CRD is installed; the schema is in `deploy/operator/crds/`.

Owned objects (all owner-referenced, applied with server-side apply):
ConfigMap `<name>-config`, Service `<name>`, Deployment `<name>`,
optional HPA `<name>` and PVC `<name>-state`. Env vars, probes,
security context, `/dev/kvm` hostPath and the fleet-sockets volume
match the Helm chart, so a state volume can move between chart and
operator installs.

## Install (from `main`, until the next release)

```sh
kubectl apply -k deploy/operator          # CRDs, RBAC, operator Deployment
kubectl create secret generic nanovm-tokens \
  --from-literal=NANOVM_API_TOKENS=acme:change-me
kubectl apply -f deploy/operator/samples/snapshot.yaml
kubectl apply -f deploy/operator/samples/mock-deployment.yaml
```

Samples: `mock-deployment.yaml`, `fleet-deployment.yaml`,
`autoscaled-deployment.yaml`, `snapshot.yaml`. For one namespace only,
use `rbac-namespaced.yaml` and `--watch-namespace`.

## Registries and air-gapped clusters

Nothing assumes Docker Hub. Images are published to
`ghcr.io/<owner>/nanovm-operator` and
`…/nanovm-control-plane-kvm`. A `NanoVMDeployment.spec.image` or
`--default-image` without a registry host (e.g. `nanovm/cp:1`) is
rejected, so the runtime never falls back to Docker Hub. Mirror both
images to a private registry.

The full operator reference, including the complete status model and
upgrade notes, lives in
[`docs/kubernetes-operator.md`](https://github.com/ip888/Rust-nano-vm/blob/main/docs/kubernetes-operator.md).
