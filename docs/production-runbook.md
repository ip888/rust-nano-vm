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

## TLS and ingress contract

The control-plane process speaks plaintext HTTP. TLS termination is the
deployer's responsibility — the chart's `Service` exposes port 8080, and
every production deployment is expected to put an authenticated-TLS
listener in front of it (Fly `services.ports`, an nginx / Envoy /
HAProxy ingress on Kubernetes, or a cloud load balancer). This section
documents the contract nanovm assumes of that listener so a security
reviewer can map it against the deployment they actually run.

**Required of the TLS front end:**

* **TLS 1.2 or higher.** Reject TLS 1.0 and 1.1. TLS 1.3 preferred.
* **Cipher allow-list (TLS 1.2).** Restrict to AEAD suites with forward
  secrecy: `ECDHE-ECDSA-AES128-GCM-SHA256`,
  `ECDHE-ECDSA-AES256-GCM-SHA384`, `ECDHE-ECDSA-CHACHA20-POLY1305`,
  `ECDHE-RSA-AES128-GCM-SHA256`, `ECDHE-RSA-AES256-GCM-SHA384`,
  `ECDHE-RSA-CHACHA20-POLY1305`. Disable all non-AEAD and all static-RSA
  suites.
* **HSTS.** `Strict-Transport-Security: max-age=31536000; includeSubDomains`
  on every response once the deployment is behind a stable domain.
* **Redirect `http://` → `https://`.** The chart's Service does not
  serve plaintext on the public port; if the ingress exposes 80,
  redirect it rather than proxying.
* **Preserve `Authorization` and `X-Forwarded-For`.** The control plane
  reads the bearer token out of `Authorization`; the audit log uses the
  client IP from `X-Forwarded-For` when a trusted proxy is in front
  (see `NANOVM_TRUSTED_PROXIES`).
* **No body buffering or transparent recompression on snapshot
  export.** The `/v1/snapshots/:id/export` path streams raw bytes;
  ingresses that buffer or gzip the response can balloon memory and
  reject multi-GiB snapshots. On nginx: `proxy_request_buffering off;
  proxy_buffering off;` for that path, and no `gzip on` block on
  that route. On Envoy / HAProxy the equivalent controls apply.

**Optional, recommended for regulated deployments:**

* **Mutual TLS (client certificates).** Terminate at the ingress, pass
  a verified subject in a trusted header (`X-Client-Subject` is a
  common choice), and restrict `/v1/*` to that header's presence at
  the ingress layer. The control plane does not itself verify client
  certificates — bearer tokens are the application credential — but
  mTLS at the edge narrows the pre-auth attack surface to the TLS
  stack of the ingress. **The ingress must overwrite the header on
  every request unconditionally**; nanovm does not strip an inbound
  copy from an untrusted hop, so a client that sends the header
  directly would otherwise forge its own subject.
* **OCSP stapling.** Required by some procurement reviewers; serve the
  stapled response rather than making clients fetch it.
* **IP allow-list on the ingress.** `/v1/keys` especially benefits from
  being reachable only from an operator bastion.

**What the control plane itself enforces (independent of the ingress):**

* Every `/v1/*` route requires `Authorization: Bearer <token>` unless
  the `NANOVM_ALLOW_ANONYMOUS=1` escape hatch is set (see G15 in
  [threat-model.md](threat-model.md)).
* Mutating requests are JSONL-logged with a token fingerprint when
  `NANOVM_AUDIT_LOG` is set.
* The admin surface (`POST /v1/keys`, billing portal) is gated by the
  `Admin` role on top of the token check.

### Fly.io reference deployment

The public landing (`nanovm.app`) uses Fly's built-in TLS: Cloudflare
DNS points at the Fly app with Proxy status = **DNS only** (grey
cloud); Fly issues Let's Encrypt certs and terminates TLS on its
edge. Do **not** flip Cloudflare to Proxied without first installing a
Cloudflare Origin Certificate — the Let's Encrypt renewal will fail
silently and the site will go HTTPS-insecure. See the top of
[../CLAUDE.md](../CLAUDE.md) for the full rule.

### Ingress reference (Kubernetes + nginx)

Satisfying the contract above with ingress-nginx takes **two**
changes. The protocol floor, cipher allow-list, and HSTS keys are
controller-wide and live on the ingress-nginx controller's ConfigMap
— applying them as per-Ingress annotations is silently ignored.
Only `force-ssl-redirect` (and `ssl-redirect`) are real per-Ingress
annotations.

```yaml
# 1. Controller-wide: TLS floor, ciphers, HSTS.
apiVersion: v1
kind: ConfigMap
metadata:
  name: ingress-nginx-controller
  namespace: ingress-nginx
data:
  ssl-protocols: "TLSv1.2 TLSv1.3"
  ssl-ciphers: >-
    ECDHE-ECDSA-CHACHA20-POLY1305:ECDHE-RSA-CHACHA20-POLY1305:
    ECDHE-ECDSA-AES128-GCM-SHA256:ECDHE-RSA-AES128-GCM-SHA256:
    ECDHE-ECDSA-AES256-GCM-SHA384:ECDHE-RSA-AES256-GCM-SHA384
  hsts: "true"
  hsts-max-age: "31536000"
  hsts-include-subdomains: "true"
---
# 2. Per-Ingress: redirect http → https for nanovm specifically.
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata:
  name: nanovm
  annotations:
    nginx.ingress.kubernetes.io/force-ssl-redirect: "true"
    nginx.ingress.kubernetes.io/ssl-redirect: "true"
spec:
  ingressClassName: nginx
  tls:
    - hosts: [api.example.com]
      secretName: nanovm-tls
  rules:
    - host: api.example.com
      http:
        paths:
          - path: /
            pathType: Prefix
            backend:
              service:
                name: nanovm
                port:
                  number: 8080
```

If the controller's ConfigMap is not under your control (shared
cluster, managed ingress controller), ask the platform team to set
those keys cluster-wide — a per-Ingress nginx override exists only
for a very small subset of the key set, and `ssl-protocols` /
`ssl-ciphers` / `hsts*` are not in it.

Operators running a different ingress controller should reproduce
the same four properties (protocol floor, cipher allow-list, HSTS,
plaintext redirect) in its native syntax. On Envoy / HAProxy / AWS
ALB / GCLB those knobs are on the listener object directly, not
split across two resources.

## Validation status and external blockers

CI (`production-gate` job) runs lint/render matrix, builds and smoke-tests the
image, and installs, upgrades and rolls back the chart on kind with the mock
backend. Not verifiable in CI: a real fleet install, which needs `/dev/kvm`
and a delegated cgroup v2 subtree on a bare-metal or nested-virt node.
