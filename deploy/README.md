# Deploying `nanovm-control-plane`

The deployment examples below default to the **mock** backend. The image
name and a successful health check do not establish KVM execution. For a
local guest, follow the [host checks](../docs/kvm-host.md) and
[reference catalogue](../tools/demo/README.md) before configuring a fleet.
Verify the guest response and cleanup on each target host.

> **Already deployed?** See [ONBOARDING.md](ONBOARDING.md) for the operator playbook on turning a signed customer into a billable tenant in ~10 minutes (token issuance → ingress → per-org telemetry → billing query).
>
> **Enterprise / on-prem / air-gap install?** See [enterprise/README.md](enterprise/README.md) for the network-isolated deploy path, support-boundary matrix, feature-flag guidance, and SBOM / cosign verification.

## Fly.io

The repository's [fly.toml](../fly.toml) deploys the website. Use a
separate app configuration for the control plane. Check device and
cgroup access on the target before considering fleet mode. The runtime
image has BusyBox only, so run HTTP checks from an authorized client.

## Kubernetes via Helm

### One-time node setup

For fleet only, match `nodeSelector` to the labels on your KVM nodes.
Check the group ID with `stat -c %g /dev/kvm` on each target and adapt
the [chart values](helm/nanovm/values.yaml) to the node permissions.
Device access alone is insufficient for fleet mode.

### Install

Use an existing Secret in the target namespace with a
`NANOVM_API_TOKENS` key. Keep the matching bearer token available to
your client. Choose a verified image tag from the revision you tested.

```sh
helm install nanovm ./deploy/helm/nanovm \
  --namespace nanovm \
  --set-string image.tag="${NANOVM_IMAGE_TAG:?set a verified image tag}" \
  --set tokensSecret.existingSecret=nanovm-tokens
```

### Verify

```sh
kubectl -n nanovm port-forward svc/nanovm 8080:8080
```

From a second terminal with `NANOVM_TOKEN` set, inspect the configured label.

```sh
curl -fs http://127.0.0.1:8080/v1/health \
  -H "Authorization: Bearer ${NANOVM_TOKEN:?set the client token}" | jq .backend
# Default label: "mock"
```

## Docker on a single host

For a local API check, use a private environment file containing
`NANOVM_API_TOKENS`. Use the same client check as above. The default
mock backend needs no device mapping.

```sh
docker run --rm --name nanovm \
  -p 127.0.0.1:8080:8080 \
  --env-file "${NANOVM_ENV_FILE:?set the private file path}" \
  "ghcr.io/ip888/nanovm-control-plane-kvm:${NANOVM_IMAGE_TAG:?set a verified image tag}"
```

## What gets shipped

| Component | Image | Use case |
|---|---|---|
| `Dockerfile` | `ghcr.io/ip888/nanovm-control-plane` | mock backend, dev / smoke tests |
| `Dockerfile.kvm` | `ghcr.io/ip888/nanovm-control-plane-kvm` | Fleet binaries included, mock by default |

The Helm chart uses the fleet-capable image. Its `config.backend` defaults
to `mock`. Before selecting `fleet`, verify access to `/dev/kvm`, a writable
delegated cgroup v2 subtree and adequate snapshot storage. Review
[`config.fleet.prerequisitesConfirmed`](helm/nanovm/values.yaml) with the
operator. The chart sets the fleet health label to `kvm-fleet`.

## Default kernel + rootfs (server-side fallback)

The files bundled at `/usr/local/share/nanovm/` include Firecracker's ELF
`vmlinux`. NanoVM's KVM worker expects a Linux bzImage. Switching backends
or replacing the filesystem alone cannot make that kernel boot.

For the [catalogue examples](../tools/demo/README.md), use a verified
[initramfs template](../docs/templates.md#initramfs-templates). It supplies
the kernel and archive and skips the default disk. For a block guest,
provide compatible files at paths visible to the worker. The following
variables supply defaults for omitted fields on a direct creation request.

| Variable | Purpose |
|---|---|
| `NANOVM_DEFAULT_KERNEL_PATH` | Absolute path to the guest bzImage |
| `NANOVM_DEFAULT_ROOTFS_PATH` | Absolute path to a disk the guest kernel can mount |
| `NANOVM_DEFAULT_KERNEL_CMDLINE` | Guest-specific boot arguments used for an omitted or empty command line |

Creating a VM and starting it are separate requests. After creation,
call `POST /v1/vms/{id}/start`, check application readiness and destroy
the VM with `DELETE /v1/vms/{id}` when finished.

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
