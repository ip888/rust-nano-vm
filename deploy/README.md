# Deploying `nanovm-control-plane`

Three production paths, ordered by setup cost.

> **Already deployed?** See [ONBOARDING.md](ONBOARDING.md) for the operator playbook on turning a signed customer into a billable tenant in ~10 minutes (token issuance → ingress → per-org telemetry → billing query).
>
> **Enterprise / on-prem / air-gap install?** See [enterprise/README.md](enterprise/README.md) for the network-isolated deploy path, support-boundary matrix, feature-flag guidance, and SBOM / cosign verification.

## Path 1 — Fly.io (~5 minutes)

Fly.io's performance machines expose `/dev/kvm` directly. Cheapest way to get a real-KVM nanovm online today.

```sh
flyctl launch --image ghcr.io/ip888/nanovm-control-plane-kvm:latest \
  --name nanovm-acme \
  --vm-cpu-kind performance \
  --vm-memory 4096 \
  --region iad
flyctl secrets set NANOVM_API_TOKENS="acme:$(openssl rand -hex 24)"
flyctl deploy
```

Confirm `/dev/kvm` is available and the backend self-reports as `kvm`:

```sh
flyctl ssh console -C 'curl -fs http://127.0.0.1:8080/v1/health \
  -H "Authorization: Bearer <your-token>" | jq .backend'
# → "kvm"
```

## Path 2 — Kubernetes via Helm (production shape)

Works on any cluster whose nodes expose `/dev/kvm`. Tested on:
- AWS EKS with `m5.metal` / `c5.metal` node groups
- GKE with `c2-standard-*` nodes (nested virt opt-in)
- on-prem bare metal with the KVM kernel module loaded

### One-time node setup

Label the KVM-capable nodes so the chart's `nodeSelector` finds them:

```sh
kubectl label node <node-name> nanovm.app/kvm=true
```

If your nodes use a non-standard `kvm` group GID (Debian = 36, RHEL = 78), set it in your override:

```yaml
podSecurityContext:
  runAsGroup: 36   # or 78 for RHEL-family
  fsGroup: 36
```

### Install

The chart **requires** either `config.apiTokens` or `tokensSecret.existingSecret` to be set — it won't render an auth-disabled deployment by default. Two shapes:

```sh
# Inline tokens (fine for dev / first-boot).
helm install nanovm ./deploy/helm/nanovm \
  --namespace nanovm --create-namespace \
  --set config.apiTokens="acme:$(openssl rand -hex 24),globex:$(openssl rand -hex 24)"

# Bring-your-own Secret (recommended for prod: managed by sealed-secrets / ExternalSecrets / Vault).
kubectl -n nanovm create secret generic nanovm-tokens \
  --from-literal=NANOVM_API_TOKENS="acme:$(openssl rand -hex 24)"
helm install nanovm ./deploy/helm/nanovm \
  --namespace nanovm --create-namespace \
  --set tokensSecret.existingSecret=nanovm-tokens
```

To deliberately run auth-off on a throwaway cluster, set `config.apiTokens=NONE` (literal string).

Production overrides worth setting:

```yaml
image:
  tag: "0.0.3"  # pin to a released version, never `latest`

# Tokens managed out-of-band — chart doesn't render its own Secret.
tokensSecret:
  existingSecret: nanovm-tokens

config:
  forkQuotaPerSec: 50
  warmPoolPerSnapshot: 8
  snapshotStore: "s3://acme-nanovm-snapshots/prod"

serviceMonitor:
  enabled: true           # if you run Prometheus Operator

ingress:
  enabled: true
  className: nginx
  hosts:
    - host: api.nanovm.acme.com
      paths: [{path: /, pathType: Prefix}]
  tls:
    - hosts: [api.nanovm.acme.com]
      secretName: nanovm-tls
```

### Verify

```sh
kubectl -n nanovm port-forward svc/nanovm 8080:8080 &
curl -fs http://127.0.0.1:8080/v1/health \
  -H "Authorization: Bearer <acme-token>" | jq .backend
# → "kvm"
```

## Path 3 — AWS Nitro bare-metal (`*.metal`)

Use this when you want a single-tenant deploy without K8s overhead.

```sh
# 1. Spin up an m5.metal (or c5.metal, c6id.metal, ...).
# 2. Confirm /dev/kvm is exposed:
ls -l /dev/kvm
# crw-rw---- 1 root kvm 10, 232 Jun 27 ... /dev/kvm

# 3. Install docker (or podman) + the nanovm image:
sudo apt-get install -y docker.io
sudo docker pull ghcr.io/ip888/nanovm-control-plane-kvm:latest

# 4. Run with /dev/kvm mapped through:
sudo docker run -d --restart unless-stopped \
  --name nanovm \
  --device /dev/kvm \
  -p 8080:8080 \
  -e NANOVM_API_TOKENS="acme:$(openssl rand -hex 24)" \
  ghcr.io/ip888/nanovm-control-plane-kvm:latest
```

systemd unit for the same: `deploy/systemd/nanovm.service` (TODO follow-up).

## What gets shipped

| Component | Image | Use case |
|---|---|---|
| `Dockerfile` | `ghcr.io/ip888/nanovm-control-plane` | mock backend, dev / smoke tests |
| `Dockerfile.kvm` (this PR) | `ghcr.io/ip888/nanovm-control-plane-kvm` | production, real KVM |

The Helm chart defaults to the KVM image; switch the `image.repository` to the plain repository if you want the mock backend in cluster (useful for staging clusters without `/dev/kvm`).

## Default kernel + rootfs (server-side fallback)

By default the KVM backend requires each `POST /v1/vms` request to specify `kernel` and `rootfs` paths — the control plane doesn't ship an opinionated Linux. To let clients call `POST /v1/vms {}` (empty body) and get a working VM, set three env vars pointing at a kernel + rootfs already present on the machine / inside the container:

| Env var | Purpose | Example |
|---|---|---|
| `NANOVM_DEFAULT_KERNEL_PATH` | Absolute path to a kernel image (`vmlinux` or `bzImage`) | `/usr/local/share/nanovm/vmlinux` |
| `NANOVM_DEFAULT_ROOTFS_PATH` | Absolute path to a rootfs image | `/usr/local/share/nanovm/rootfs.ext4` |
| `NANOVM_DEFAULT_KERNEL_CMDLINE` | Kernel cmdline for the default boot | `console=ttyS0 reboot=k panic=1 pci=off root=/dev/vda rw` |

Server-side defaults **only apply when the request field is unset**. For `kernel` / `rootfs` an explicit request value wins over the default. `cmdline` is a special case — the wire type can't distinguish an omitted field from an explicit empty string, so an empty cmdline is treated as "unset" and falls through to the default; deliberately-empty cmdlines are a rare backend-specific need (`flat_binary` VMs) that doesn't pass through this code path. Unset any of the three env vars and callers must supply that field on every request.

Since #148, `Dockerfile.kvm` bakes a Firecracker sample kernel + rootfs at `/usr/local/share/nanovm/` and sets `NANOVM_DEFAULT_KERNEL_PATH` / `NANOVM_DEFAULT_ROOTFS_PATH` so `docker run ghcr.io/ip888/nanovm-control-plane-kvm` boots a demo VM against `POST /v1/vms {}` out of the box. Override at runtime with `-v /host/img:/img -e NANOVM_DEFAULT_KERNEL_PATH=/img/vmlinux …` or Helm `extraVolumes` + `env`.

## Forwarding a guest HTTP service

Request a guest port when creating a VM:

```json
{
  "memory_mib": 2048,
  "port_forwards": [
    { "guest_port": 8080, "host_address": "127.0.0.1", "host_port": 0 }
  ]
}
```

Supplying `port_forwards` selects the smoltcp userspace network backend
automatically. `host_port: 0` asks the OS for an available loopback port.
The create/fork response returns that allocated endpoint, and the same
mapping is reconstructed for snapshot restores.

External clients should use the authenticated control-plane proxy rather
than publishing each VM's dynamic port:

```text
GET  /v1/vms/{id}/ports/8080/actuator/health
POST /v1/vms/{id}/ports/8080/api/orders?validate=true
```

The second path is determined by the guest service URL; `/api/orders` in
this example follows the fixed `/ports/8080` proxy prefix. The proxy
preserves the HTTP method, headers, request body, path, and query string.

## Honest non-features

- **No auto-scaling.** VM ids, worker processes, and host endpoints are still process-local. Keep this as one control-plane replica and rediscover resource ids after a restart.
- **Optional one-node recovery.** Set `NANOVM_RECOVERY_STATE_PATH` and `NANOVM_SNAPSHOT_STORE` on persistent storage to reconcile VM/snapshot intent and ownership before serving traffic. See [`docs/restart-recovery.md`](../docs/restart-recovery.md). This does not provide multi-node locking or replicated state.
- **No cross-region replication.** S3 snapshot store enables cross-region restore, but the control plane itself is single-region per deployment.

## Observability

`/metrics` is exposed unauthenticated by design (matches the
Prometheus exporter convention). Either keep the listener on a private
network OR add a reverse-proxy ACL. The chart's optional
`serviceMonitor.enabled=true` flips on Prometheus Operator scraping.

### Logs

Set `NANOVM_LOG_FORMAT=json` on every reachable deployment. The binary
then emits newline-delimited JSON tracing events that drop straight
into Loki / Datadog / CloudWatch / OpenSearch without a regex parser
in between. Levels are still controlled by `RUST_LOG` (default
`info`).

### Prometheus + Grafana

Drop-in configs live under `deploy/prometheus/` and `deploy/grafana/`:

| File                                            | Purpose                                       |
|-------------------------------------------------|-----------------------------------------------|
| `deploy/prometheus/prometheus-scrape.yaml`      | Static + Kubernetes-SD scrape job for nanovm  |
| `deploy/prometheus/host-capacity.yaml` | Optional KVM host memory, snapshot space and telemetry warnings |
| `deploy/prometheus/alerts.yaml`                 | 4 production alerts (down / latency / pool / throttle) |
| `deploy/prometheus/slo-rules.yaml`              | SLO recording rules + multi-window burn-rate alerts (see [`docs/slo.md`](../docs/slo.md)) |
| `deploy/grafana/dashboards/nanovm-overview.json`| Operator-facing dashboard with the headline 6 panels |
| `deploy/grafana/dashboards/nanovm-slo.json`     | SLO view: availability, fork success, latency, warm-pool hit rate + 30d error-budget tiles |

The Grafana dashboards expect a Prometheus datasource and a `job`
template variable that defaults to `nanovm`. Import them via Grafana →
Dashboards → New → Import → upload JSON.

The control-plane alerting rules assume a scrape `job_name: nanovm` (matches the
example scrape config). Rename if yours differs. The SLO burn-rate
alerts depend on the recording rules in `slo-rules.yaml`; load both
files together.

### Optional KVM host capacity alerts

Use `deploy/prometheus/host-capacity.yaml` with an existing private Linux
node_exporter job. The rules evaluate each host individually. A warning
fires after five minutes below the reserve, or after five minutes with an
unreachable exporter or a missing memory or filesystem metric.

1. Replace `nanovm-host` with the job name for your KVM hosts.
2. Run `findmnt -T /path/to/your/snapshots -no TARGET` on the host. Replace
   both `mountpoint="/"` selectors with the matching node_exporter label.
   Choose separate rules for pools with different mounts.
3. Adjust both thresholds to your workload. The example reserves 2,816 MiB
   each for host RAM and available disk, enough to budget one 2,048 MiB guest
   and one full snapshot with 768 MiB spare in each pool. Increase the reserve
   for concurrent launches, snapshots and longer operator response times.
4. Verify the rules before loading them into Prometheus. The test cases use
   the sample job, mount and thresholds. Adapt a copy for local changes.

```sh
cd deploy/prometheus
promtool check rules host-capacity.yaml
promtool test rules tests/host-capacity.test.yaml
```

Continue checking admission limits before every launch. These alerts only
see host-wide metrics. They cannot detect tighter cgroup limits, shared
RAM-backed snapshot storage, exhausted inodes, or targets removed from
service discovery. Monitor discovery separately. Test delivery in your own
alert routing setup before relying on these warnings.

### Metrics reference

Series the control plane exposes today:

| Metric                                       | Type    | Labels   | Description                                        |
|----------------------------------------------|---------|----------|----------------------------------------------------|
| `nanovm_up`                                  | gauge   | —        | Always `1` while the process is serving.           |
| `nanovm_forks_total`                         | counter | `token`  | Successful forks. `token` is a non-secret fingerprint. |
| `nanovm_forks_total_by_org`                  | counter | `org`    | Successful forks bucketed by caller org (PR-A2).   |
| `nanovm_fork_latency_ms_sum`                 | counter | —        | Sum of per-fork wall-time (ms).                    |
| `nanovm_fork_latency_ms_count`               | counter | —        | Number of latency observations.                    |
| `nanovm_fork_latency_ms_sum_by_org`          | counter | `org`    | Per-org fork latency sum (PR-A2).                  |
| `nanovm_fork_quota_throttled_total`          | counter | `token`  | Forks rejected by per-token quota.                 |
| `nanovm_fork_quota_throttled_total_by_org`   | counter | `org`    | Per-org throttle counts (PR-A2).                   |
| `nanovm_warm_pool_hits_total`                | counter | —        | Forks served from the warm pool.                   |
| `nanovm_warm_pool_misses_total`              | counter | —        | Forks that fell through to a cold restore.         |

Avg fork latency = `rate(sum) / rate(count)`. Hit rate = `hits / (hits + misses)`.
