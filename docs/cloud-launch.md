# Cloud service launch

Architecture and launch phases for `nanovm.app` as a paid,
multi-tenant managed service. Companion to
[production-readiness.md](production-readiness.md), which defines the
testable gates each phase must meet.

## Goal

Monetise `rust-nano-vm` as a managed cloud. Customers call a REST
API, get sub-second JVM forks, pay per fork-second and per
snapshot-GB-month. KVM access stays on hosts the project operates;
customers never touch infrastructure.

Why a managed service rather than bring-your-own-cluster first:

- Fewer unknowns per sale — no customer K8s version matrix, no
  CPU-flag matrix, no firewall discussions in the first conversation.
- Usage-based billing is natural; onboarding does not require a PO.
- The engine already runs behind an HTTP API; the operator and Helm
  chart become internal tooling for our own fleet rather than a
  support surface.

The open-source distribution (Helm chart, operator, Java SDK,
Testcontainers driver) stays shipped and public. Customers who
cannot send workload off-prem fall back to self-hosting from the
same binaries. The cloud is the default; self-host remains the
escape hatch.

## High-level architecture

Four logical planes, each independently deployable. The code already
splits along these boundaries; the launch exercise is to run each
plane on suitable infrastructure, not to rewrite.

```
                     ┌────────────────────────────────────────┐
                     │  Edge                                  │
                     │  nanovm.app (landing, console, docs)   │
                     │  Cloudflare DNS (grey cloud)           │
                     │  Fly anycast → TLS terminate           │
                     └───────────────┬────────────────────────┘
                                     │
          ┌──────────────────────────┴──────────────────────────┐
          │                                                     │
┌─────────▼──────────┐                         ┌────────────────▼─────────┐
│ Control plane      │                         │ Billing + identity plane │
│ nanovm-control-    │────── org/token ───────▶│ - Stripe customers        │
│ plane (axum)       │                         │ - usage_reporter          │
│ - REST /v1/*       │                         │ - sign-up / sso           │
│ - fork-quota       │                         │ - spend caps              │
│ - per-org scoping  │                         │                           │
│ - audit, metrics   │                         │ Postgres (managed)        │
└─────────┬──────────┘                         └───────────────────────────┘
          │ gRPC/vsock
          │
┌─────────▼──────────────────────────────────────────────────────────────┐
│ Fleet plane (KVM data plane)                                           │
│ - nanovm-fleet process per host (parent)                               │
│ - nanovm-vmm-child per VM (jailed, seccomp, chroot)                    │
│ - nanovm-jailer launches children                                      │
│ - snapshot-store on local NVMe + replicated to object store            │
│ - guest-agent on vsock                                                 │
│ Bare-metal KVM hosts; one DC now, two at pilot, three at GA            │
└─────────┬──────────────────────────────────────────────────────────────┘
          │
┌─────────▼──────────────────────────────────────────────────────────────┐
│ Storage plane                                                          │
│ - S3-compatible object store for snapshot bodies (versioned +         │
│   object-lock)                                                         │
│ - Managed Postgres for ownership + billing metadata + tokens         │
│ - Loki or managed log sink for audit + control-plane logs            │
│ - Prometheus + Grafana + Alertmanager (on-call pager)                │
└────────────────────────────────────────────────────────────────────────┘
```

### What already exists in the tree

- Control plane: `crates/control-plane` — org-scoped routes, token
  auth, fork quota, metrics, OpenAPI, audit, snapshot export.
- Fleet plane: `crates/nanovm-fleet`, `crates/nanovm-vmm-child`,
  `crates/nanovm-jailer`, `crates/vm-kvm`.
- Snapshot store with S3 feature: `crates/snapshot` +
  `--features s3` on the control plane.
- Billing + Stripe scaffolding: `crates/control-plane/src/billing*`
  under `--features billing` (not wired into `AppState` yet).
- Edge (landing + docs): `web/` on Fly.io, nanovm.app.
- Kubernetes operator + Helm chart stay as the self-host product.

### What must be built

Covered in detail by section-specific threads. The parts this thread
owns end-to-end are:

1. Fork-seconds + storage-GB-month metering in `metrics.rs` and the
   billing reporter.
2. Per-org storage cap, concurrent-VM cap, egress cap.
3. Customer spend cap (soft + hard).
4. Per-org hard-delete endpoint (`DELETE /v1/orgs/:id/data`).
5. Status-page surface (either a hosted provider or an
   `/v1/status` endpoint that a static site renders).

Parts handed off:

- Seccomp default-on, jailer hardening, snapshot signing — security
  threads.
- Fork entropy reseed, vsock-in-snapshot — the vsock thread.
- SLO alerting, Grafana — the SLO thread.
- Market-gap research — the market thread.

## Hosting for the KVM data plane

The data plane needs bare-metal access to `/dev/kvm` with modern
Intel VT-x or AMD-V. Nested KVM on shared cloud VMs is slow and
flaky and is not an option for a production SLO.

Pricing is volatile and often depends on config, region and
one-time setup fees. Do not commit this document to a figure —
check each provider's own pricing page at the moment of decision:

- Hetzner dedicated root servers — <https://www.hetzner.com/dedicated-rootserver/>
  (the AX line for AMD/KVM).
- OVHcloud Rise — <https://eco.ovhcloud.com/en/rise/>.
- Latitude.sh Metal — <https://latitude.sh/pricing>.
- phoenixNAP Bare Metal Cloud — <https://phoenixnap.com/bare-metal-cloud/pricing>.
- Vultr Bare Metal — <https://www.vultr.com/pricing/#bare-metal>.
- AWS EC2 `.metal` (reserve for customers that require AWS-region
  billing) — <https://aws.amazon.com/ec2/pricing/on-demand/>.

Note that Equinix Metal is **not** an option: the provider has
announced the service is being wound down.

Qualitative shape of the market today:

- Hetzner AX-line dedicated root servers are generally the
  cheapest EU KVM-capable capacity, with no hourly billing but no
  setup fee on most SKUs.
- OVHcloud RISE is close in price, EU + NA + APAC footprint, with
  included DDoS protection and an installation fee on the smallest
  SKUs.
- Latitude.sh and phoenixNAP are pricier but offer true per-hour
  billing, useful for pilot capacity bursts.
- Vultr Bare Metal sits between Hetzner and Latitude.sh on price
  and offers hourly billing.
- AWS `.metal` is a cost step up of roughly an order of magnitude
  over the EU-dedicated options.

**Recommendation for the pilot:** start on Hetzner (×2 in separate
Hetzner DCs for availability) for the KVM data plane. Fly.io for
the edge (already there) and for the control plane container until
the data-plane host can absorb it. Managed Postgres via Neon or
Fly Postgres. S3-compatible object store via Cloudflare R2 (no
egress fee) for snapshot bodies.

Rationale: EU-primary matches the current customer-conversation
geography, Hetzner has a long track record for KVM workloads, and
the setup is reversible — OVH RISE is a one-config-change failover
if Hetzner can't meet an SLA. Confirm the latest price on the
pages above before committing.

Decision is Ihor's; see the cards at the end of this document.

## Launch phases

### Phase 0 — Private pilot (weeks 0–4)

**Scope.** One host (or two, same provider, different DC) running
the full stack. Two or three hand-provisioned design-partner orgs.
No public sign-up. Billing can run in "measure but don't invoice"
mode. Goal: prove the data plane under real workloads.

**Required gates** (from production-readiness.md): 1.1–1.3, 1.5,
1.7, 2.1, 2.2, 2.4, 2.7–2.9, 3.1–3.6, 4.1–4.4, 5.1–5.3, 6.1,
6.5–6.7, 8.1–8.2, 10.1–10.3.

**Must close before Phase 0 ships:** 2.3 (seccomp default-on) is a
launch-gate per §2 of production-readiness.md; it moves out of
"required for Phase 0" only once the security thread closes it.
The remaining §2 open items (2.5, 2.6) are defence-in-depth and
can land during Phase 0.

**Explicitly deferred:** self-serve sign-up, SSO, status page, DPA,
tax.

### Phase 1 — Open pilot with billing (weeks 4–10)

**Scope.** Self-serve sign-up over Stripe (or chosen provider),
real invoicing (test mode first, then live). Public pricing page.
Status page live. Per-org spend cap enforced.

**Required gates** (added on top of Phase 0): 1.4, 1.8 (console or
magic-link email), 2.3, 2.5-2.6, 4.5-4.7, 5.4-5.7, 6.2-6.4, 7.1-7.5,
7.7, 8.3, 9.1-9.2, 9.4, 10.4-10.5.

**Explicitly deferred:** SSO, DPA templates, sub-processor list.

### Phase 2 — Public launch (weeks 10–16)

**Scope.** Open, no waitlist. SOC-2-adjacent policies (not
certified; policies written and followed). Multi-region data plane
(two DCs minimum). Tax handled (Stripe Tax or Paddle MoR).

**Required gates:** every row in production-readiness.md green.

**Reversibility.** A customer can export every snapshot of their
org via the already-shipped `snapshot_export` surface; closing an
account triggers a hard-delete with a documented SLA.

## Should we split the service into pieces?

The brief asks whether we can launch pieces earlier than others
and whether splitting into several services helps customers.

**Launching pieces separately: yes.** The four planes above are
already decoupled. We can land Phase 0 with the fleet plane on one
KVM host, the control plane on Fly, billing on `--features billing`
in "measure only" mode, and the edge on nanovm.app — each ships
independently.

**Splitting the product surface for customers: no, not yet.**
Customers want "one URL, one key, pay-as-you-go". Breaking the
single API into "fork service" + "snapshot service" + "guest-agent
service" adds integration cost for them and buys us nothing a
single `/v1/*` surface does not already give us. The internal
split (planes) is for us; the external surface stays one product.

Revisit if a customer specifically asks for direct access to the
snapshot store (as a disaster-recovery product) or for only the
guest-agent + jailer (as a sandbox primitive). Both would be
plausible open-core follow-ups.

## Open decisions for Ihor

These cannot be made inside the thread; they change spend, legal
posture, or live infrastructure.

1. **Payments provider.** Stripe (current scaffolding) vs Paddle
   (merchant-of-record, handles global tax) vs Lemon Squeezy
   (simple MoR, lower volume ceiling).
2. **Hosting for the data plane.** Pilot on Hetzner (recommended)
   vs OVHcloud RISE vs Latitude.sh.
3. **Managed Postgres.** Neon vs Fly Postgres vs Hetzner-hosted.
4. **Object store.** Cloudflare R2 (no egress) vs Backblaze B2 vs
   AWS S3.
5. **Status page.** A hosted provider vs a static page driven
   by `/metrics`.
6. **Legal.** Jurisdiction of incorporation drives DPA template
   choice and tax posture.

Each is posted to this thread as a decision card with a
recommendation and the reason.
