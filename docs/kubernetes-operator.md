# Kubernetes operator

`nanovm-operator` (`crates/nanovm-operator`, Rust / kube-rs) reconciles two
custom resources in group `nanovm.app/v1alpha1` into the same workload the
Helm chart (`deploy/helm/nanovm`) renders. The chart stays the simplest
install; the operator adds a declarative API, snapshot references,
warm-pool intent, autoscaling and status reporting.

Rust was chosen over Go because the workspace, toolchain pin and CI are
Rust; reconciliation is separated from the API client (`Cluster` trait) so
the full control loop is tested against an in-memory API server.

## Resources

### `NanoVMSnapshot` (`nvsnap`)

| Field | Meaning |
|---|---|
| `spec.snapshotId` | Control-plane snapshot id (`NANOVM_SANDBOX_SNAPSHOT_ID`) |
| `spec.store` | `file:///…` or `s3://…` (`NANOVM_SNAPSHOT_STORE`) |
| `spec.warmPoolPerSnapshot` | Default warm-pool depth for consumers |

Status: `phase` (`Ready` / `Invalid`), `consumers`, conditions `Ready`, `InUse`.

### `NanoVMDeployment` (`nvd`, scale subresource)

Key fields: `image` (must name a registry host), `backend` (`mock` default,
`fleet`), `tokensSecretRef`, `replicas`, `kvm`, `fleet`, `config`,
`snapshotRef`, `warmPool.perSnapshot`, `persistence`, `autoscaling`,
`service`, `resources`, `nodeSelector`, `tolerations`, `affinity`,
`extraEnv`. Run `kubectl explain nanovmdeployment.spec` once the CRD is
installed; the schema is in `deploy/operator/crds/`.

Owned objects (all owner-referenced, applied with server-side apply):
ConfigMap `<name>-config`, Service `<name>`, Deployment `<name>`, optional
HPA `<name>` and PVC `<name>-state`. Env vars, probes, security context,
`/dev/kvm` hostPath and the fleet-sockets volume match the Helm chart, so a
state volume can move between chart and operator installs.

## Install

```sh
kubectl apply -k deploy/operator          # CRDs, RBAC, operator Deployment
kubectl create secret generic nanovm-tokens \
  --from-literal=NANOVM_API_TOKENS=acme:change-me
kubectl apply -f deploy/operator/samples/snapshot.yaml
kubectl apply -f deploy/operator/samples/mock-deployment.yaml
```

Samples: `mock-deployment.yaml`, `fleet-deployment.yaml`,
`autoscaled-deployment.yaml`, `snapshot.yaml`. For one namespace only, use
`rbac-namespaced.yaml` and `--watch-namespace`.

## Registries and air-gapped clusters

Nothing assumes Docker Hub. Images are published to
`ghcr.io/<owner>/nanovm-operator` and `…/nanovm-control-plane-kvm`. A
`NanoVMDeployment.spec.image` or `--default-image` without a registry host
(e.g. `nanovm/cp:1`) is rejected, so the runtime never falls back to Docker
Hub. Mirror both images to a private registry, retag in
`deploy/operator/deployment.yaml` (`kustomize edit set image`) and use
`spec.imagePullSecrets`. `Dockerfile.operator` pins its base images by
digest; mirror those for offline builds.

## KVM stays opt-in

`backend: mock` is the default and never touches `/dev/kvm`. `backend:
fleet` requires `fleet.prerequisitesConfirmed: true` and exactly one of
`kvm.enabled` (hostPath) or `kvm.devicePluginRequest` (device plugin, not both); it
also needs persistence, as in the chart. See
[production-runbook.md](production-runbook.md) for node prerequisites. The
operator itself needs no KVM and runs on any cluster.

## Status, phases and conditions

Phases: `Pending` (dependency missing, nothing created), `Progressing`,
`Ready`, `Degraded`, `Recovering`, `Stopped` (scaled to zero), `Invalid`.
Conditions: `Accepted`, `SnapshotResolved`, `TokensReady`, `Ready`,
`Available`, `Progressing`, `Recovering`. `lastTransitionTime` changes only
when a condition's status flips; status is written only when it changed.

## Restart and recovery semantics

* The operator is stateless; on restart it re-lists and re-reconciles
  everything. Server-side apply makes this idempotent.
* A pod restart keeps the PVC (`Recreate` strategy when persistent), so the
  control plane replays its journal (see
  [restart-recovery.md](restart-recovery.md)). While restarts are counted
  and no replica is ready the phase is `Recovering`.
* A deleted or invalid `NanoVMSnapshot` never tears down a running
  workload: the last resolved snapshot stays rendered and the phase is
  `Degraded`. A missing tokens Secret holds a new workload (`Pending`) and
  leaves a running one untouched.
* The PVC has no owner reference when `persistence.retainOnDelete: true`
  (default, like the chart's `resource-policy: keep`), so deleting the CR
  does not delete state. Delete it explicitly to reclaim storage.
* Token Secret changes roll the pods via a `checksum/tokens-secret`
  annotation; ConfigMap changes via `checksum/config`. Secrets are polled
  on the reconcile interval (60 s when ready, 10 s otherwise), not watched.

## Warm pool and autoscaling

`warmPool.perSnapshot` (falling back to the snapshot's
`warmPoolPerSnapshot`) is exported as `NANOVM_WARM_POOL_PER_SNAPSHOT` and
requires `snapshotRef`; `fleet.warmPoolSize` sets idle workers.
`autoscaling` creates an HPA (CPU and/or memory) targeting the Deployment
and the operator then stops writing `spec.replicas`. Removing the block
deletes the HPA. Autoscaling requires `persistence.enabled: false` because
persistent state is single-writer, and the Service uses ClientIP affinity
because sandbox ownership is node-local; use it for stateless/mock tiers.

## Limits

No leader election (run one replica; the manifest uses `Recreate`), no
conversion webhooks (`v1alpha1` only), no admission webhook (validation
runs in the reconciler and is surfaced as the `Accepted` condition).

## Tests

`cargo test -p nanovm-operator` runs unit tests plus the envtest-equivalent
suite (`tests/reconcile.rs`) driving the real reconcilers against
`FakeCluster`, and manifest tests (`tests/manifests.rs`) that fail if the
checked-in CRDs drift from the code. Regenerate with:

```sh
cargo run -p nanovm-operator -- crds --out-dir deploy/operator/crds
```
