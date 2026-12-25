# Monetisation strategy

> **Note (2026-12-25):** the ICP and offering tables below reflect
> the Java-only pivot of 2026-09-21. The project has since moved
> to a **hybrid direction** (AI-agent sandbox API as primary, Java
> as secondary on the same engine) — see `CLAUDE.md § Product
> direction` and `docs/STAGES.md § Stage 10`. Treat the Java ICP
> material here as reference until this doc is rewritten in its
> own PR.

A plan for turning `rust-nano-vm` into revenue. The product is
ready-enough technically: the engine, SDKs, Testcontainers
driver, Helm chart and Kubernetes operator all exist; `v0.0.3`
is tagged. The gap is distribution, not capability.

This doc is a **working plan**, not a committed strategy. It
exists to be edited.

## 1. Where we are today

| Dimension | State |
|---|---|
| Code licence | Apache-2.0 **OR** MIT — maximally permissive. |
| Public surface | `nanovm.app` landing, qualification assessment, OSS repo on GitHub. |
| Lead intake | Email-first from the assessment form; optional webhook relay. No CRM. |
| Product offerings | OSS binaries + Helm chart + Java SDK + Testcontainers driver + K8s operator. All free. |
| Revenue | **Zero.** |
| Benchmarks | Spring Petclinic warm-fork 3.37 ms p50, reproducible on consumer hardware. Documented in `BENCHMARKS.md`. |
| Reference deployment | None external yet. The project author's host runs the demo. |

The permissive licence is a deliberate choice: it maximises
adoption friction-free, which matters at zero-brand stage.
Changing it later is painful and usually reduces trust with the
existing community — do not relicense without a clear reason and
a legal review.

## 2. Target customer (ICP)

Not everyone needs sub-second JVM cold-start. The customers who
do are a narrow set:

**Primary ICP — the "scale-out is painful" Java shop:**

- Mid-to-large Java enterprise (financial services, telco,
  logistics, retail backend, insurance). Specifically: shops
  whose Spring Boot / Quarkus / Micronaut services take
  10-60+ seconds to cold-start.
- Running on **Kubernetes** (vanilla or OpenShift) in a
  **private DC** or **private VPC**. Not pure AWS Lambda
  (SnapStart solves this on Lambda's own terms).
- Already paying the per-pod JVM warmup tax one of three
  expensive ways:
  1. Over-provisioning (idle pods eating RAM).
  2. Slow HPA ramps that fail SLO during traffic spikes.
  3. Reduced deployment cadence to avoid cold-start pain.
- Has at least 1 FTE of platform / SRE capacity to integrate
  a new primitive. Will NOT be sold to shops expecting
  one-click magic.

**Secondary ICP — CI shops on big JVM suites:**

- Companies running `@SpringBootTest` suites that re-boot the
  full app per class, taking 30-120 min total per build.
- The Testcontainers driver is the entry point. "Fork the warm
  context per test class" is a more approachable pitch than
  "replace your production runtime".

**Explicitly OUT of scope** (for v1):

- Serverless developers already on Lambda SnapStart.
- Non-JVM shops (Go, Rust, Python — the cold-start problem is
  different and smaller in magnitude).
- Hobbyists / individuals. Sales ACV below $25k is not worth
  the touch time.

## 3. Pricing + packaging options

Four candidate models, from least to most invasive. Each should
be read as "could work" not "we are doing this".

### 3.a Open-core

OSS engine stays Apache/MIT. Some features become commercial-only
in a separate `nanovm-enterprise` distribution:

- Multi-tenant control plane with per-tenant audit logs, SAML /
  OIDC SSO, role hierarchy, soft-delete + compliance retention.
- Operator features: fleet-wide snapshot replication across
  clusters, cross-region warm pools, automated version bumps
  of the control-plane image.
- Managed snapshot catalogue (curated vetted base snapshots per
  JVM vendor × version).

**Pros:** aligns with how customers already think about
"enterprise" vs "community" (Grafana, Redis, Elastic before the
licence change). Keeps OSS momentum.

**Cons:** needs ongoing discipline about which features go OSS
vs enterprise. Attracts "we'll just fork and build it ourselves"
from a certain class of customer.

### 3.b Managed service (SaaS)

Host the control plane + fleet for the customer. They push
their image, we store the warm snapshot, their traffic flows
through our API. Usage-based pricing:

- $X per fork (volume tiers).
- $Y per snapshot-GB-month storage.
- Flat platform fee per tenant for isolation guarantees.

**Pros:** recurring revenue, central telemetry, no customer-
infra burden. Removes the "integrate microVM into your K8s
stack" barrier.

**Cons:** high COGS (compute + storage + network), competes
with the hyperscalers' own margins. Needs real SRE operation
before we can accept the SLAs enterprises expect. Private-DC
customers (our ICP) often won't move workload to a shared
cloud — security / compliance pushback.

### 3.c Support contracts on OSS

OSS stays OSS. Sell paid support tiers:

| Tier | Response time | Named engineer | Price range |
|---|---|---|---|
| Community | best-effort GitHub | — | free |
| Standard | 1 business day | shared pool | $50-80k / yr |
| Premium | 4 business hours, 24×5 | dedicated | $120-180k / yr |
| Enterprise | 1 hour P1, 24×7 | with escalation to the author | $200-400k / yr |

**Pros:** enterprise procurement already knows how to buy
this. Predictable revenue. Scales linearly with FTE.

**Cons:** scales linearly with FTE. Labour-intensive. Hard to
grow past a handful of customers without hiring.

### 3.d Marketplace listings

Publish the production image on AWS / Azure / GCP marketplaces
as a pay-per-hour listing. Customer deploys into their own
account; billing rides their existing cloud contract.

**Pros:** procurement friction is zero ("add to shopping
cart"). Marketplaces handle revenue share, taxes, invoicing.

**Cons:** 10-30% marketplace cut. Low-touch sales means low
ACV; the customer never talks to us and churns silently.

## 4. Recommended phasing

A reasonable sequence that builds optionality without over-
committing:

### Phase A — now through Q1 2027: "earn the right to charge"

- **Goal:** land 3-5 **design partners** running the OSS in
  production or near-production.
- **How:** personal outreach + the assessment form funnel.
  Prioritise prospects whose current cold-start is
  demonstrably >15 s and whose platform team can integrate
  within 60 days.
- **Price:** **free** for design partners, in exchange for:
  1. A public reference (even redacted — "a top-10 European
     bank reduced Spring Boot scale-out p95 from 48 s to
     2.1 s").
  2. Permission to co-publish a case study.
  3. Feedback channel (weekly 30-min call).
- **Revenue:** zero. The deliverable is proof + logos.
- **Exit condition:** at least two design partners running in
  production without the author's daily involvement.

### Phase B — Q2 through Q3 2027: "first paid tier"

- **Goal:** first paid support contract.
- **How:** convert one design partner from Phase A to a
  Standard support contract; sell one more to a cold prospect
  on strength of the reference.
- **Price:** $50-80k / year for Standard. 50 % off for the
  first 3 customers in exchange for a 1-year commitment.
- **Revenue:** $100-200k ARR by end of Q3.
- **Exit condition:** two paid support customers renewed at
  least once.

### Phase C — Q4 2027: "managed service pilot"

- **Goal:** launch `nanovm.cloud` for workloads that CAN move
  off private DC. Starts invite-only.
- **How:** build on existing Helm chart as the deployment
  unit; one dedicated K8s cluster per tenant in Phase C
  (shared comes later when isolation story matures). Billing
  via Stripe metered.
- **Price:** usage-based, calibrated during pilot. Target
  gross margin ≥ 60 % at the pilot stage before public
  launch.
- **Revenue:** Phase B support MRR + a small cloud MRR from
  3-5 pilots.
- **Exit condition:** one pilot customer promotes from pilot
  to standard cloud pricing.

### Phase D — 2028: "distribution scale"

- **Goal:** two-digit paying customers; the author is not the
  sole full-time contributor.
- **How:** combine support + cloud + cloud-marketplace
  listings. Introduce open-core enterprise features only if
  there is a specific gap that a paying customer asked to
  close.
- **Price:** steady-state. Standard $60k, Premium $150k,
  Enterprise $300k. Cloud metered at published rates.
- **Revenue:** $1-3M ARR target for CY2028. Numbers to
  validate during Phase B / C.

## 5. Metrics to track per phase

Phase A: design partners signed, time-to-first-fork-in-prod,
reference case studies published.

Phase B: ACV, gross retention, support ticket volume (a proxy
for product maturity), SLO breach count.

Phase C: cloud COGS per fork, pilot gross margin, pilot NPS,
time to onboard a new tenant.

Phase D: ARR, net revenue retention, sales cycle length, CAC
payback.

## 6. Risks and mitigations

| Risk | Mitigation |
|---|---|
| **CRaC and native-image eat the market before we monetise.** CRaC is in OpenJDK; GraalVM native-image is widely available. Both solve adjacent problems. | Position on reproducible-fork (both CRaC and native-image require code / build changes; we do not). Publish side-by-side benchmarks. |
| **Procurement friction from "new vendor".** Buying infrastructure software from an unknown entity is painful. | Lead with free design partners. One strong reference reduces the next sale's friction to minutes. |
| **Private-DC sales cycle.** 6-12 months is normal. The author can't fund 12 months of zero-revenue sales. | Phase A is explicitly zero-revenue. Keep burn at a level where 12 months of outreach stays possible. Support revenue (Phase B) is the first cash flow; it MUST happen by Q3 2027 or the plan compresses. |
| **"We will just build it ourselves."** Infrastructure teams at the ICP size can replicate this with 2 engineers and 6 months. | Make OSS so obviously-correct that the build-vs-buy analysis points at buying. Publish what we've learned (snapshot format, jailer threat model, benchmark methodology). |
| **Compliance drag on SaaS.** Enterprises on private DC often cannot send workload to shared cloud (data residency, PCI DSS, bank-specific). | Keep OSS + support as the primary motion. Cloud is a Phase C option, not the cornerstone. |

## 7. What to *not* do

- **Relicensing** (BSL / SSPL / commercial-only). Loses
  community trust. Only consider if a specific competitor
  has materially damaged revenue.
- **Ad-driven free tier.** Infrastructure buyers don't tolerate
  ads anywhere near their production path.
- **Consulting as the primary motion.** Sells one engineer's
  time at a time; doesn't compound; crowds out product work.
- **Shipping a vendored database.** CLAUDE.md is explicit:
  customers bring their own DB. Do not lose that focus — the
  moment we take a position on Oracle / Postgres / RDS we
  inherit compatibility pain across the whole JDBC matrix.

## 8. Immediate next actions

Items I would take right now if funding a monetisation push,
ordered:

1. **Line up 10 Phase-A prospect conversations.** Current
   funnel: assessment form. Cost: zero code, a week of
   outbound. Each conversation ends with "would you be a
   design partner for free in exchange for a reference?".
2. **Write a case-study template.** Reusable structure for
   the reference the design partners will co-publish.
3. **Pick support tiers' deliverables.** What exactly does a
   "4 business hours" response mean operationally — who owns
   the pager, what's the escalation ladder, what's the
   maintenance window promise?
4. **Audit `nanovm.app` for Phase-B readiness.** The landing
   says "feasibility assessment" today. Phase B needs a
   "buy support" surface (even a quiet one) so the design
   partner has somewhere to convert to.
5. **Legal review of the licence and the support contract
   template.** Not before Phase A conversations start — but
   before the first contract is signed.

Items that are tempting but **should not be done yet**:

- Building a cloud control plane. Phase C, not Phase A.
- Negotiating with cloud marketplaces. Phase D.
- Relicensing. Never without a specific reason.
- Changing the OSS codebase to add enterprise-only hooks.
  Lands in open-core only when there is a customer who has
  asked for and is willing to pay for a specific capability.
