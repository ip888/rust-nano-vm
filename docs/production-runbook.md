# Production runbook: image and Helm chart

Scope: the KVM control-plane image (`Dockerfile.kvm`) and the Helm chart
(`deploy/helm/nanovm`). The Kubernetes operator is documented in
[kubernetes-operator.md](kubernetes-operator.md). Billing is out of scope.

## Build profiles and image

| Artifact | Cargo profile | Contents |
|---|---|---|
| `nanovm-control-plane` | `--features production` | `s3`, `sqlite`, `audit-sink` |
| `nanovm-vmm-child` | `--features production` | `kvm`, `virtio-net-smoltcp` |

Billing and marketplace code are **not** part of the image. The image is
reproducible: base images are pinned by digest, the Rust builder tag matches
`rust-toolchain.toml`, builds use `--locked`, and `tools/kvm-images/fetch.sh`
verifies pinned SHA-256s for the kernel and rootfs.
`scripts/production-gate.sh` enforces this and checks that Dockerfile and chart
agree on backend default and state paths. `scripts/image-smoke.sh` runs the
built image read-only as uid 65532.

## Defaults (image and chart agree)

* Backend defaults to `mock`. The fleet backend is never enabled implicitly.
* Writable state lives only under `/var/lib/nanovm` (PVC) plus `/tmp` and
  `/var/run/nanovm` (emptyDir). Root filesystem is read-only; all capabilities
  dropped; non-root.
* State on the PVC: `audit/audit.jsonl`, `tokens.json`, `ownership.sqlite`,
  `recovery.json`, `snapshots/`, `fleet-snapshots/`.
* Deployment strategy is `Recreate` (single writer to the PVC);
  `replicaCount > 1` with persistence is rejected at render time.
* The PVC carries `helm.sh/resource-policy: keep`, so `helm uninstall` does not
  delete data.

## Probes

| Probe | Path | Meaning |
|---|---|---|
| startup | `/healthz` | process is up (up to 60 failures allowed for warm-pool fill) |
| liveness | `/healthz` | process is responsive; never depends on storage |
| readiness | `/readyz` | every configured state directory can be written (503 otherwise) |

`/v1/health` is authenticated and reports the backend; it is not used by probes.
At startup the server refuses to start if state directories are unwritable, a
fleet numeric env var is malformed, or the jailer/worker binaries are missing.

## Install

```sh
helm install nanovm deploy/helm/nanovm -n nanovm --create-namespace \
  --set tokensSecret.existingSecret=nanovm-tokens
```

### Enabling the KVM fleet

Only after every item below is true on the target nodes:

1. `/dev/kvm` exists and the pod's group (`podSecurityContext.runAsGroup`, 36
   Debian / 78 RHEL) can open it, or a KVM device plugin is installed.
2. The pod can write a delegated cgroup v2 subtree (required by the jailer).
3. Nodes are selected via `nodeSelector` (for example `nanovm.app/kvm: "true"`).
4. The PVC is sized for snapshots (default 10Gi; use `config.snapshotStore=s3://…`
   for durable shared snapshots).

Then:

```sh
helm upgrade --install nanovm deploy/helm/nanovm -n nanovm --reuse-values \
  --set config.backend=fleet --set config.fleet.prerequisitesConfirmed=true
```

Without `prerequisitesConfirmed=true`, or with `kvm.enabled=false` and no
`kvm.devicePluginRequest`, rendering fails. SIEM sinks and other env can be
added via `extraEnv` / `extraEnvFrom`.

## Upgrade and rollback

```sh
# 1. Quiesce: stop writers so SQLite, journal and token files are consistent
kubectl -n nanovm scale deploy/nanovm --replicas=0
# 2. Archive the retained PVC from a helper pod (mount claim nanovm-state at /state)
#    e.g. tar -C /state -cf /backup/nanovm-state.tar .
# 3. Resume
kubectl -n nanovm scale deploy/nanovm --replicas=1

helm upgrade nanovm deploy/helm/nanovm -n nanovm --reuse-values --set image.tag=<new> --wait
helm history nanovm -n nanovm
helm rollback nanovm <revision> -n nanovm --wait
```

Because the strategy is `Recreate`, there is a short downtime on each rollout;
`/readyz` gates traffic until state directories are writable again. Recovery
semantics for VMs across restarts are described in
[restart-recovery.md](restart-recovery.md). If a rollback must also revert state
written by a newer version, restore the quiesced archive taken above (again with the deployment scaled to 0).

## Troubleshooting

* Pod `CrashLoopBackOff` with a message naming a path: that directory is
  not writable; check `persistence.*`, `fsGroup`, and the storage class.
* Pod running but `NotReady`: `/readyz` returns the failing directories in its body.
* Fleet start failure naming the jailer/worker: image and chart paths diverged;
  run `scripts/production-gate.sh`.

## Validation status and external blockers

CI (`production-gate` job) runs lint/render matrix, builds and smoke-tests the
image, and installs, upgrades and rolls back the chart on kind with the mock
backend. Not verifiable in CI: a real fleet install, which needs `/dev/kvm`
and a delegated cgroup v2 subtree on a bare-metal or nested-virt node.
