# Stages

Delivery plan for `rust-nano-vm`. Each **Stage** is a shippable
slice with a PR title that begins `Stage N: …`. Numbering started
at **Stage 5** when productisation became distinct from core
engine work; everything before that landed as ordinary features
across many PRs and is treated here as foundation, not a numbered
stage.

Status key: ✅ done · 🟡 in flight · ⚪ planned.

---

## Foundation (pre-Stage 5)

The engine, backends and control plane that ship as `v0.0.1` /
`v0.0.2` / `v0.0.3`. Highlights:

- `vm-core` hypervisor trait + `vm-mock` + `vm-kvm` backends.
- Snapshot / fork primitive (MAP_PRIVATE CoW).
- virtio-mmio, virtio-vsock, virtio-fs, virtio-net (userspace smoltcp).
- Control-plane REST API with bearer tokens, per-token quotas,
  Prometheus metrics, OpenAPI contract.
- Guest agent on static musl, framed vsock RPC, streaming exec.
- `nanovm` CLI.
- `cargo-fuzz` harnesses.
- Java rootfs + petclinic demo, cold/warm/fork benchmark harness.

Details live in [`PLAN.md`](PLAN.md) and
[`architecture.md`](architecture.md); the git log before
commit `e66aed0` is the audit trail.

---

## Stage 5 — Production image + Helm chart ✅

PR [#324](https://github.com/ip888/rust-nano-vm/pull/324),
merged 2026-11-29 (approx).

- `Dockerfile.kvm` pinned by digest, digest-pinned base images,
  profile-named build stages.
- `deploy/helm/nanovm/` chart: Deployment, Service, ConfigMap,
  Secret, PVC, HPA, RBAC. `helm lint` + render matrix in CI
  (`scripts/production-gate.sh`).
- `production image and helm gate` job added to CI.

## Stage 6 — Java SDK ✅

PR [#326](https://github.com/ip888/rust-nano-vm/pull/326).

- `clients/java/`: idiomatic Java 17 SDK — `NanoVmClient`,
  `VmResource`, `SnapshotResource`, typed request / response /
  error models, Maven + Gradle builds.
- Test coverage: `NanoVmClientTest` + `OpenApiCompatibilityTest`
  (asserts the SDK's request shape against the server's OpenAPI
  contract).
- `Java 17 SDK` CI job.

## Stage 7 — Testcontainers Java driver ✅

Commit `9a8bb04`.

- `clients/java-testcontainers/`: `NanoVmContainer` (JUnit-ready
  Testcontainers driver), `NanoVmEndpoint`, `NanoVmWait` +
  `NanoVmWaitStrategy`, a JUnit sample.
- Uses the Stage 6 SDK underneath; integration tests run against
  a mock backend.

## Stage 8 — Kubernetes operator ✅

PR [#338](https://github.com/ip888/rust-nano-vm/pull/338),
merged as `11c5547`.

- `nanovm-operator` on `kube-rs` (moved to sibling repo
  [ip888/rust-nano-vm-k8s](https://github.com/ip888/rust-nano-vm-k8s)
  on 2026-12-27): CRDs
  `NanoVMSnapshot` + `NanoVMDeployment`, reconciliation loop
  with status conditions, warm-pool intent, HPA, Helm-compatible
  Pod/Service/ConfigMap/Secret/PVC rendering, restart/recovery
  semantics, RBAC, kustomize manifests, samples, `Dockerfile.operator`,
  CI CRD-drift check, `docs/kubernetes-operator.md`, envtest-equivalent
  suite against an in-memory `FakeCluster`.

## Beyond Stage 8 — proposed

These aren't committed yet. Pick one as Stage 9; the order
below is a recommendation, not a requirement.

### Stage 9 (option A) — Observability + SLO formalisation ⚪

- Formal SLOs in `docs/slo.md` (cold-start p95 < 50 ms with warm
  pool ≥ 1, fork p95 < 80 ms, fork success rate ≥ 99.9 % over
  30 d).
- Prometheus recording rules for each SLO (error budget) in
  `deploy/prometheus/`.
- Operator exports a `slo` metric per NanoVMDeployment so
  external observability can alert on budget burn.
- Load-test harness (locust / k6) producing a reproducible
  benchmark result that goes into the README.

### Stage 9 (option B) — Security hardening + SBOM ⚪

- `docs/threat-model.md`: trust boundaries (host ↔ guest,
  control plane ↔ operator ↔ tenant), assumed attackers, each
  mitigation mapped to code.
- `cargo auditable` + `syft` SBOM published with every tag.
- `codeql` + `semgrep` GitHub-Actions security scans in CI.
- `nanovm-jailer` seccomp filter reviewed + documented; audit
  trail recorded for the current drop/allow list.
- Signed release artifacts (cosign) + attestation.

### Stage 9 (option C) — Docs site + onboarding ⚪

- Static site at `docs.nanovm.app` (MkDocs or similar) with:
  concepts, quickstart, operator guide, SDK guide,
  Testcontainers tutorial, benchmarking, troubleshooting.
- Linked from the nanovm.app landing.
- Every major concept has a runnable example (petclinic
  variants).

### Stage 10 — Monetisation plumbing ⚪

**2026-12-25 direction decided:** hybrid managed cloud service —
AI-agent sandbox API first, Java as second use on the same engine.
See `CLAUDE.md` § Product direction and the customer-needs
research at `/mnt/project-files/research/customer-needs-2026-12.md`.

Work tracked by this stage (each a separate PR / thread):

- Python + TypeScript SDKs for the sandbox API (re-introduced,
  not resurrected from `pre-java-pivot`).
- Snapshot / template registry with public starter templates
  (node, python, headless chrome).
- Per-sandbox egress allow-list policy (continuation of thread
  "Control sandbox network access", PR #382).
- Per-fork billing SKU and Stripe metered-usage plumbing with
  MRR-tier floor to absorb payment processing overhead.
- Audit log of every sandbox exec (tenant, command, exit, stdout
  hash) suitable for SOC2 roadmap.
- Public status page and SLO wiring (Stage 9A).
- Web console (create sandbox, terminal, filesystem view).

Hosting spend for the live service is **not yet approved**;
Ihor will pick the host when the SDK + registry PRs are
substantially green. US bare-metal candidates: Latitude.sh Miami,
OVHcloud US (Virginia / Hillsboro), Vultr Bare Metal Miami.

### Stage 11 — ARM64 (v2 goal) ⚪

Explicitly a v2 goal in `PLAN.md`. Opens AWS Graviton and Apple
Silicon dev hosts. The KVM backend is x86-specific today; porting
requires virtio-mmio quirks, bootstrap differences, serial driver
selection, and a parallel kernel fragment.

---

## GA definition (post-Stage 9/10)

A `v1.0.0` GA announcement needs **all** of:

1. Stage 8 merged (K8s operator in users' hands).
2. One of Stage 9 options landed (observability OR hardening OR
   docs — ideally all three before GA).
3. Stage 10 scoped and either shipped OR explicitly deferred to
   `v1.1` with a documented distribution model.
4. Reproducible headline benchmark on commodity hardware
   published to `BENCHMARKS.md` and repeated on every tagged
   release.
5. One real external deployment (internal to the author, or an
   early design partner) running on tagged artefacts without
   hand-held tooling.

Items 1 and 4 are mechanical. Items 2, 3 and 5 are judgement
calls that the stage-9 decision influences.
