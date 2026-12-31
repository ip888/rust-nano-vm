# CLAUDE.md — working rules for `rust-nano-vm`

## Product direction (as of 2026-12-25)

The project's product line is a **hybrid cloud sandbox engine** with two
first-class applications on one KVM-snapshot/fork-many core:

1. **AI-agent / code-execution sandbox API (primary, first segment).**
   Managed per-sandbox microVM with sub-second cold-start and fork,
   Python + TypeScript SDKs, snapshot/template registry, per-sandbox
   egress policy, per-fork billing, audit log, SLA. This is the first
   paid cloud service to launch, driven by the 2026-12-25 segment
   decision (see `docs/STAGES.md`).
2. **Java workloads (secondary, same engine).** Sub-second cold-start
   and fork for Spring Boot, Quarkus, Micronaut, served from the same
   control plane. On-prem / private cloud / OpenShift remain
   first-class targets where AWS Lambda Managed Instances is not an
   option.

The core primitives (KVM snapshot/restore, MAP_PRIVATE fork-many,
jailer, control-plane) are DB-agnostic and JDK-vendor-agnostic by
design: we do not build or ship per-database snapshots (Postgres,
Oracle, MySQL, …) and do not integrate with any specific DB licensing
or masking stack. Customers bring their own images and their own
database wherever it lives.

### Context for the 2026-12-25 hybrid direction

- The 2026-09-21 Java-only pivot was reopened by the customer-needs
  research at `/mnt/project-files/research/customer-needs-2026-12.md`.
  Platform signals (Modal Sandboxes ~$300M run rate, E2B ~$120M, Daytona
  $1B valuation) show paying demand in the AI-agent sandbox segment;
  managed Java cold-start outside AWS has a much narrower market.
- Fork-many is no longer technically unique: `zeroboot` (Apache-2.0,
  ~0.8 ms CoW KVM fork) and `forkd / Sandstorm` (Apache-2.0, 126 ms
  clone) exist in open source. Our differentiator is production
  hardening around the fork: jailer with seccomp + landlock, signed
  snapshots with SBOM (Stage 9 option B, picked 2026-12-23), egress
  policy, audit log, SLO (Stage 9 option A), threat model (merged),
  plus enterprise contract.
- Previously-cut AI-agent code paths (Python/TS SDKs, MCP bridge,
  marketplace, Stripe billing) will be **re-introduced deliberately**
  as part of the sandbox-API relaunch, not resurrected wholesale from
  `pre-java-pivot`. Each piece ships through a normal Stage PR with
  current security posture applied.

## Public URLs

- **Production landing:** <https://nanovm.app> (Fly.io app `nanovm-web`,
  Cloudflare-registered domain, Fly-issued Let's Encrypt certs). DNS
  records live in Cloudflare with Proxy status = DNS only (grey cloud)
  so Fly can renew the TLS cert via Let's Encrypt. **Do not flip to
  Proxied** without first switching to a Cloudflare Origin Cert — the
  renewal will fail silently and the site will go HTTPS-insecure.
- **Fly built-in URL** (<https://nanovm-web.fly.dev>) is 301-redirected
  to `nanovm.app` by `web/next.config.ts` so Google doesn't index the
  duplicate. Keep both reachable; keep only `nanovm.app` canonical.
- The GitHub repo (`ip888/rust-nano-vm`) stays the single source of
  truth. The crate workspace is still named `rust-nano-vm` internally;
  renaming the repo to match the public domain is a separate decision
  and not part of the current roadmap.

## PR lifecycle: review comments are part of "ready"

**Before reporting that a PR is "ready to merge" or marking it out of
draft, ALWAYS check Copilot / human review comments on that PR and
resolve every technically valid one in the same PR (or as an explicit
follow-up the user has agreed to).**

Lesson from session 2026-06-24: shipped PRs #98, #99, #102, #103 without
checking review comments, then discovered 19 legitimate Copilot findings
after merge — including real bugs (RPC race on shared `RequestId(1)`,
unbounded SSE channel, missing-Exit silent fall-through). Had to land a
follow-up sweep (#104) that should have been part of the original PRs.

**The check is cheap and the cost of skipping it is real.** After pushing
a branch and creating the PR, before flipping to ready-for-review:

1. `mcp__github__pull_request_read` with `method=get_review_comments` and
   the PR number.
2. For each unresolved thread:
   - **Tractable bug** → fix in-place, push, repeat.
   - **Tractable doc/test nit** → fix in-place, push, repeat.
   - **Ambiguous / architecturally significant** → ask the user via
     `AskUserQuestion` before deciding.
   - **Genuinely out-of-scope** → skip with a short explanation in the
     PR description.
3. Only then mark ready / report "ready to merge" to the user.

If Copilot hasn't posted yet (it usually takes ~5 min), schedule a
short `ScheduleWakeup` or just wait — `webhook` notifies on review
comments. Don't claim "no review comments yet" as final.

This rule applies to **every** PR opened from this repo, not just ones
the user explicitly asks to check.

## Other notes

- The workspace's `kvm` feature must stay opt-in. `cargo test --workspace`
  needs to be green without `/dev/kvm` so portable CI works.
- Real-KVM integration tests under `crates/vm-kvm/tests/*_boot.rs`
  follow a skip-when-fixtures-missing pattern. New ones should match it.
- Feature branches must use concise, descriptive names that reflect the
  deliverable, such as `production-http-lifecycle`, `snapshot-recovery`,
  `java-sdk`, or `testcontainers-driver`. Do not use an assistant-name
  prefix such as `claude/`; use `feat/` or `fix/` only when it improves
  clarity.
- Target platforms (v1): Linux + KVM on x86_64 (Intel VT-x, AMD-V).
  OpenShift and vanilla Kubernetes are first-class deployment targets.
  ARM64 (aarch64) is a v2 goal; the KVM backend is x86-specific today.
- The Kubernetes operator and its deploy manifests live in the sibling
  repository `ip888/rust-nano-vm-k8s`. Changes that affect `vm-core` /
  `vmm-ipc` types the operator or its downstream fleet reads need to
  be rolled forward there by bumping the pinned git rev.
- AI-agent code paths (Python/TS SDKs, snapshot/template registry,
  per-sandbox egress policy, per-fork billing, audit log, web
  console) are in scope again under the 2026-12-25 hybrid direction.
  Reintroduce them through fresh Stage PRs with current security
  posture applied, not by cherry-picking `pre-java-pivot` wholesale;
  the old branch is reference material, not a shipping path.
