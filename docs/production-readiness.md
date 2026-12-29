# Production readiness

Testable release criteria for running `rust-nano-vm` as a paid,
multi-tenant cloud service. Each row cites the code or asset that
proves it, or marks the gap. Status key: ✅ met · 🟡 partial · 🔴 gap.

The companion document [cloud-launch.md](cloud-launch.md) picks the
architecture and the launch phases that these criteria gate.

## Trust boundaries that must hold at GA

1. Tenant A cannot read tenant B's state (snapshots, VMs, exec output,
   files, audit records, usage).
2. A compromised guest cannot escape the KVM/jailer boundary.
3. A stolen bearer token cannot be used past revocation (minutes,
   not days).
4. A control-plane crash does not lose durable state (snapshots,
   tokens, ownership, audit).
5. Secrets never appear in logs, CI artifacts, container images or
   git history.

Each criterion below maps to at least one of these boundaries.

## 1. Identity, tenancy and access

| # | Criterion | Evidence | Status |
|---|---|---|---|
| 1.1 | Every request carries a bearer token bound to exactly one `OrgId`. | `crates/control-plane/src/auth.rs`, `require_token` middleware; test `auth::tests`. | ✅ |
| 1.2 | Cross-org reads of VM or snapshot return `404 Not Found` (not `403`, no existence leak). | `crates/control-plane/src/ownership.rs` + routes. | ✅ |
| 1.3 | Runtime token issue + revoke endpoint, admin-only. | `crates/control-plane/src/keys.rs`. | ✅ |
| 1.4 | Self-serve sign-up flow for new tenants (email + email-verified org creation). | — | 🔴 |
| 1.5 | Role matrix enforced on every mutating route (`admin`, `developer`, `viewer`). | `auth.rs` doc block, `require_role`. | ✅ |
| 1.6 | SSO (OIDC) for the console. | — | 🔴 |
| 1.7 | Tokens at rest protected under the same threat model as `NANOVM_API_TOKENS` (Helm/Fly/K8s Secret parity). | `crates/control-plane/src/auth.rs` — in-memory + atomic JSON snapshot at `NANOVM_TOKEN_STORE_PATH`; the file lives under the same mount as the operator-managed env secret, so file-system access = secret-manager access. Plaintext on disk is deliberate (see the module doc at `auth.rs:262`). | 🟡 — adequate for pilot; for GA add KMS envelope encryption and a token-rotation story so a leaked disk snapshot stops being catastrophic. |
| 1.8 | Password / credential reset flow for console users. | — | 🔴 (console not built). |

**Launch gate:** 1.1, 1.2, 1.3, 1.5, 1.7 (full) required. 1.4/1.6/1.8
required only once a self-serve console ships; a hand-provisioned
pilot phase can defer them.

## 2. Isolation

| # | Criterion | Evidence | Status |
|---|---|---|---|
| 2.1 | Guest cannot access host filesystem outside its jail. | `crates/nanovm-jailer` + PR #361 adds `chroot`. | 🟡 — needs PR #361 merged + validated on a real-KVM host. |
| 2.2 | Jailer drops to a non-root uid/gid. | `--run-as-uid`/`--run-as-gid` (PR #350 merged). | ✅ |
| 2.3 | Seccomp default-on in production builds. | `NANOVM_SECCOMP=1` not default yet (G3 gap in threat model). | 🔴 |
| 2.4 | Deny-list covers high-risk syscalls (bpf, keyctl, perf_event, process_vm_*, swapon, migrate_pages). | PR #350. | ✅ |
| 2.5 | Argument-filtering on `ioctl`, `clone`, `openat`, `socket`. | G1 open gap. | 🔴 |
| 2.6 | Landlock for the jailer's filesystem view. | G1 open gap. | 🔴 |
| 2.7 | Guest<->host vsock is the only data channel; no shared host fs by default. | `virtio-vsock`, no virtio-fs default. | ✅ |
| 2.8 | Fork does not leak previous tenant's entropy or TLS state. | PR #352 + G4 Option A (PR #363 draft). | 🟡 |
| 2.9 | Snapshot store signed; ownership of a snapshot cannot be forged by a crafted file. | G10 PR #362 merged. | ✅ |

**Launch gate:** 2.1, 2.2, 2.3, 2.7, 2.9 required. 2.4-2.6, 2.8 are
defence-in-depth and strongly recommended but not strict blockers if
the KVM boundary itself is intact and audited.

## 3. Secrets, keys and the supply chain

| # | Criterion | Evidence | Status |
|---|---|---|---|
| 3.1 | No secret committed to git. | `.gitignore`, no secrets found in tree; audit on every PR. | ✅ |
| 3.2 | All production secrets (Stripe, SIEM webhook, S3, DB) wired via env or K8s Secret, documented. | `docs/production-runbook.md`. | ✅ |
| 3.3 | Container images signed with cosign + SBOM attestation. | `docs/signed-releases.md`, release workflow. | ✅ |
| 3.4 | Binary tarballs ship SBOM + SHA-256. | Same. | ✅ |
| 3.5 | CodeQL + semgrep on CI. | PRs #358/#359 (G7/G8) merged. | ✅ |
| 3.6 | Dependency review on every PR (`cargo deny`). | `deny.toml`. | ✅ |
| 3.7 | Automated rotation procedure for the control-plane master token. | — | 🔴 |
| 3.8 | A runbook for revoking a leaked customer token within 5 min. | — | 🔴 |

**Launch gate:** 3.1-3.6 required. 3.7-3.8 before first paying customer.

## 4. Durability, backup and recovery

| # | Criterion | Evidence | Status |
|---|---|---|---|
| 4.1 | Snapshots are persistent across pod restarts. | PVC + `snapshot_store` (filesystem or S3 feature). | ✅ |
| 4.2 | S3-backed snapshot store supported. | `--features s3` in `control-plane`. | ✅ |
| 4.3 | Ownership DB survives restarts. | `ownership.sqlite` on PVC. | ✅ |
| 4.4 | Audit log survives restarts, append-only. | `audit/audit.jsonl`, logrotate copytruncate. | ✅ |
| 4.5 | Automated restore test runs weekly in CI (or before release). | — | 🔴 |
| 4.6 | Documented RPO + RTO. | — | 🔴 |
| 4.7 | S3 bucket is versioned and has object-lock for tamper-evidence. | Must be enforced by deploy template, not code. | 🟡 — require in cloud-launch Helm values. |

**Launch gate:** 4.1-4.4 required. 4.5-4.7 before first paying customer.

## 5. Observability, SLO and on-call

| # | Criterion | Evidence | Status |
|---|---|---|---|
| 5.1 | SLOs defined for availability, fork latency, fork success. | `docs/slo.md`. | ✅ |
| 5.2 | Prometheus recording rules for SLO + error budget burn. | `deploy/prometheus/slo-rules.yaml`. | ✅ |
| 5.3 | Grafana dashboard. | `deploy/grafana/dashboards/nanovm-slo.json`. | ✅ |
| 5.4 | Alerting wired to a pager (PagerDuty/Opsgenie). | Operator decision; chart has `alertmanager` ServiceMonitor. | 🟡 |
| 5.5 | Status page surface for customers. | — | 🔴 |
| 5.6 | Runbook per alert. | `docs/production-runbook.md` covers image/chart ops; no per-alert runbook yet. | 🟡 |
| 5.7 | Per-tenant usage exported (fork-seconds, bytes, snapshot-GB-month). | `nanovm_forks_total_by_org`, `nanovm_fork_latency_ms_sum_by_org` (cumulative fork wall-time per org — covers "fork-seconds"), `nanovm_fork_quota_throttled_total_by_org` in `crates/control-plane/src/metrics.rs`. | 🟡 — fork count and fork-time per org are there; still need snapshot-GB-month and bytes-egressed per org. |

**Launch gate:** 5.1-5.3 required. 5.4-5.7 before first paying customer.

## 6. Abuse, quota and rate limits

| # | Criterion | Evidence | Status |
|---|---|---|---|
| 6.1 | Per-token fork quota (token-bucket, Retry-After). | `fork_quota.rs`. | ✅ |
| 6.2 | Per-org snapshot storage cap. | [Count reservations and byte check](../crates/control-plane/src/org_limits.rs) in [snapshot admission](../crates/control-plane/src/routes.rs). Existing bytes only, no reservation for the next snapshot. | 🟡 |
| 6.3 | Per-org concurrent-VM cap. | [VM reservations](../crates/control-plane/src/org_limits.rs) for create, restore and fork. Verify coverage for ephemeral jobs and across replicas. | 🟡 |
| 6.4 | Egress bandwidth cap per tenant (virtio-net). | — | 🔴 |
| 6.5 | Request-size + body-timeout limits at the HTTP layer. | `tower-http` limits in `routes.rs`. | ✅ |
| 6.6 | Guest is memory-capped (cgroup or KVM). | VM memory bounded at create time. | ✅ |
| 6.7 | Guest is CPU-capped (cgroup). | Jailer applies cgroup. | 🟡 — verify + document. |

### Verify capacity limits on an isolated control plane

Set `NANOVM_MAX_VMS_PER_ORG=1` and `NANOVM_MAX_SNAPSHOTS_PER_ORG=1`
before starting a disposable instance. Use a developer token and a prepared
guest with a working snapshot and fork path. Each variable defaults to
unlimited when absent, empty or zero.

1. Start one VM and capture one snapshot. Keep both.
2. Try a second create, a restore and a fork. Expect HTTP 429 with
   `vm_concurrency_cap_exceeded` and a ten-second retry hint for each.
   A second snapshot should return 429 with `snapshot_count_cap_exceeded`.
   Verify the organization still has exactly one VM and one snapshot.
3. Delete the original VM and fork from its snapshot. Check the application
   response and confirm only the successful fork was counted.
4. Delete the original snapshot and capture the child. Remove the child and
   replacement snapshot. Verify both inventories are empty.

Budget separately for system-owned warm workers. The count limits apply
within one control-plane process. The optional `NANOVM_MAX_BYTES_PER_ORG`
check runs when a snapshot store is configured and sums sizes it can read.
Unavailable sizes contribute zero. The next capture can exceed the remaining
space. Maintain separate filesystem capacity checks and storage controls.

**Launch gate:** 6.1, 6.5, 6.6, 6.7 required. 6.2-6.4 before first
paying customer.

## 7. Billing and metering

| # | Criterion | Evidence | Status |
|---|---|---|---|
| 7.1 | Usage is recorded tamper-evidently per org. | Partial — fork count by org, no fork-seconds, no storage, no bytes-egressed. | 🟡 |
| 7.2 | Metering records are reconciled daily into an invoice. | `crates/control-plane/src/billing/usage_reporter.rs`. | 🟡 — plumbed, Stripe integration behind `--features billing`, not wired into `AppState`. |
| 7.3 | Stripe (or chosen provider) customer created on sign-up. | `billing.rs` `signup` handler. | 🟡 — same. |
| 7.4 | Customer can view invoices / update card via portal. | `billing_portal` handler. | 🟡 — same. |
| 7.5 | Usage is read-only in the customer console. | — | 🔴 (console not built). |
| 7.6 | Tax is handled (Stripe Tax or equivalent). | — | 🔴 (decision pending — Ihor). |
| 7.7 | A hard spend cap per org (customer-set) throttles to 429 when hit. | — | 🔴 |

**Launch gate:** 7.1, 7.2, 7.3, 7.4, 7.7 required to take money. 7.5
can be a hosted Stripe portal link at launch. 7.6 is a legal/finance
decision.

## 8. Networking

| # | Criterion | Evidence | Status |
|---|---|---|---|
| 8.1 | Control plane reached over TLS only in production. | Fly chart terminates TLS; K8s chart requires an ingress that terminates. | ✅ |
| 8.2 | Guest egress is off by default; opt-in per VM, per org. | `virtio-net` smoltcp backend, default off. | ✅ |
| 8.3 | Guest egress allow-list of hostnames supported. | — | 🔴 |
| 8.4 | DDoS/edge filtering (Cloudflare, Fly anycast). | nanovm.app is behind Cloudflare DNS-only; the API would go through Fly's anycast; needs verified rate-limit configuration. | 🟡 |

**Launch gate:** 8.1, 8.2 required. 8.3 before customers that need
outbound HTTP from the guest. 8.4 before public endpoint goes live.

## 9. Legal, policy and privacy

| # | Criterion | Evidence | Status |
|---|---|---|---|
| 9.1 | Public terms of service. | — | 🔴 |
| 9.2 | Public privacy policy (what we log, retention, deletion). | — | 🔴 |
| 9.3 | DPA template available on request. | — | 🔴 |
| 9.4 | Customer-triggered data deletion (hard-delete all snapshots + logs) within SLA. | Partial — `DELETE /v1/snapshots/:id` + `DELETE /v1/vms/:id`; no per-org nuke. | 🟡 |
| 9.5 | Breach-notification runbook. | — | 🔴 |
| 9.6 | Sub-processor list published. | — | 🔴 |

**Launch gate:** 9.1, 9.2, 9.4 required before taking money. The
others are maturity work.

### 9b. Trust and abuse posture

| # | Criterion | Evidence | Status |
|---|---|---|---|
| 9b.1 | Acceptable Use Policy + takedown workflow for crypto-mining, phishing-from-guest-egress, child safety reports. | — | 🔴 |
| 9b.2 | OFAC / sanctions screening on sign-up. | — | 🔴 (depends on payments provider — Paddle handles this; Stripe + manual at pilot). |
| 9b.3 | `security.txt` + vulnerability disclosure program. | — | 🔴 |
| 9b.4 | Data-residency commitment (EU-primary hosting → GDPR posture). | — | 🔴 |
| 9b.5 | Log retention + PII handling policy. | — | 🔴 |

**Launch gate:** 9b.1, 9b.3, 9b.5 before public launch. 9b.2 before
first live Stripe charge. 9b.4 before the first EU customer signs.

## 10. Operations

| # | Criterion | Evidence | Status |
|---|---|---|---|
| 10.1 | Deploys are zero-downtime (for the stateless control-plane path). | Deployment strategy is `Recreate` today for the control-plane because it's a single writer to the PVC. | 🟡 — see cloud-launch.md for split-writer approach. |
| 10.2 | Deploys are automated and gated on CI green. | GitHub Actions workflows. | ✅ |
| 10.3 | Rollback is one command. | `helm rollback`. | ✅ |
| 10.4 | KVM host nodes patched on a cadence, documented. | — | 🔴 (depends on hosting choice). |
| 10.5 | 2-person rule or MFA on infra console (hosting, DNS, payments). | — | 🔴 (depends on hosting choice). |
| 10.6 | Game-day / DR drill on a cadence (quarterly minimum). | — | 🔴 |
| 10.7 | Capacity-headroom alert before a host runs out of RAM or NVMe. | [Optional node_exporter rules](../deploy/prometheus/host-capacity.yaml) with [synthetic tests](../deploy/prometheus/tests/host-capacity.test.yaml). Validate thresholds, mount labels and delivery on the target hosts. | 🟡 |
| 10.8 | Incident-comms plan separate from breach-notification (how we talk to customers during an outage). | — | 🔴 |

**Launch gate:** 10.1-10.5 all required before public GA; a design-
partner pilot can accept 10.1 at `Recreate` strategy.

## Minimum set to launch a pilot that can take money

A pilot that can take money from a design partner requires every
`Launch gate` row above to be green except items explicitly deferred
by that section. The sharpest remaining gaps are:

- Seccomp default-on and full jailer hardening (2.3, 2.5, 2.6).
- Fork-seconds + storage-GB-month metering wired into the billing
  reporter (7.1 upgrade of existing partial support).
- Per-org storage + concurrency + egress caps (6.2-6.4).
- Spend cap (7.7).
- Terms, privacy policy, per-org hard-delete (9.1, 9.2, 9.4).
- Automated restore test and documented RPO/RTO (4.5, 4.6).
- Status page + per-alert runbook (5.5, 5.6).

The ones that are mechanical code changes are tracked as follow-up
PRs out of this thread; the ones that are decisions sit on a card for
Ihor (payments provider, hosting, DNS, legal).
