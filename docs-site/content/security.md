# Security

rust-nano-vm is Linux + KVM on x86_64 with a seccomp-filtered VMM
child, dropped capabilities and namespaces. This page tracks the
security surface at the project level. Code-level details live in the
individual documents linked below.

## Jailer

The VMM child runs under `nanovm-jailer` — a seccomp filter with
dropped capabilities and namespace isolation. The current drop/allow
list is versioned in-tree so every change is reviewable.

- Crate: `crates/nanovm-jailer`
- Operational notes: [`docs/production-runbook.md`](https://github.com/ip888/Rust-nano-vm/blob/main/docs/production-runbook.md)

## Supply chain

- Dependabot keeps crate and GitHub-Actions dependencies up to date.
- The `kvm` feature stays opt-in; CI builds and tests the default
  workspace on hosted runners.
- SBOM and signed-release work is tracked in pull request
  [#344 — Add signed releases with SBOMs](https://github.com/ip888/Rust-nano-vm/pull/344)
  and its design doc
  [`docs/signed-releases.md`](https://github.com/ip888/Rust-nano-vm/blob/main/docs/signed-releases.md).

## Threat model

The living threat model is PR
[#347 — threat model](https://github.com/ip888/Rust-nano-vm/pull/347),
landing as
[`docs/threat-model.md`](https://github.com/ip888/Rust-nano-vm/blob/main/docs/threat-model.md).
Individual gap threads (G1–G16) carry the follow-up fixes; the
in-flight set is tracked in the project chat.

## RBAC

Control-plane tokens are scoped per tenant. See
[`docs/rbac.md`](https://github.com/ip888/Rust-nano-vm/blob/main/docs/rbac.md).

## Reporting a vulnerability

Open a private security advisory on the repository rather than a
public issue. The repository's `SECURITY.md` — when it lands — is the
authoritative channel; until then, reach the maintainer through a
private advisory on GitHub.
