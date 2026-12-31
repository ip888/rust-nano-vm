# RBAC — role-based access control

The control plane classifies every authenticated caller into one of
three roles and gates the destructive/admin surface accordingly. The
role is attached at token-issue time (env var or, in a follow-up, IdP
group mapping) and carried in `Extension<Role>` alongside the caller's
`Extension<OrgId>` on every request.

## Roles

Ordered least → most privileged:

| Role         | Intended for                                                       | Wire name           |
|--------------|--------------------------------------------------------------------|---------------------|
| `Viewer`     | Auditors, dashboards that only need to read.                       | `viewer` / `readonly` / `read-only` |
| `Developer`  | Everyday users: create/destroy VMs, fork snapshots, run exec, sandbox actions. | `developer` / `dev` |
| `Admin`      | Org owners: mint/revoke API keys, manage billing subscription.     | `admin`             |

`Role::Admin >= Role::Developer >= Role::Viewer`. A stricter role always
satisfies a looser requirement — `require_role(caller, min)` succeeds
when `caller >= min`.

## Enforcement matrix

| Endpoint                          | Minimum role  | Denies with                          |
|-----------------------------------|---------------|--------------------------------------|
| `POST /v1/keys`                   | `Admin`       | `403 { error.code = "role_required" }` |
| `DELETE /v1/keys/:id`             | `Admin`       | `403 { error.code = "role_required" }` |
| `GET /v1/billing/portal`          | `Admin`       | `403 { error.code = "role_required" }` |
| `DELETE /v1/vms/:id`              | `Developer`   | `403 { error.code = "role_required" }` |
| `DELETE /v1/snapshots/:id`        | `Developer`   | `403 { error.code = "role_required" }` |
| `POST /v1/vms`                    | `Developer`   | `403 { error.code = "role_required" }` |
| `POST /v1/vms/:id/snapshot`       | `Developer`   | `403 { error.code = "role_required" }` |
| `POST /v1/snapshots/:id/restore`  | `Developer`   | `403 { error.code = "role_required" }` |
| `POST /v1/snapshots/:id/fork`     | `Developer`   | `403 { error.code = "role_required" }` |
| `POST /v1/sandbox/invoke`         | `Developer`   | `403 { error.code = "role_required" }` |
| every other authenticated route   | `Viewer`      | (any authenticated caller passes)    |

## Resource errors

The source API keeps `403 role_required` for insufficient privileges.
A resource lookup outside the caller's organization returns the same
HTTP 404 response as a missing resource.

```json
{"error":{"code":"not_found","message":"resource not found"}}
```

**Client migration.** Older servers may return `403 cross_org` or
resource-specific errors such as `unknown_vm`, `unknown_snapshot`,
`snapshot_not_in_store`, `unknown_key`, `template_not_found`,
`vm_port_not_forwarded`, `vm_port_not_running`, `vm_port_stopped` and
`no_billing_customer`. Update clients to handle both the older codes
and `404 not_found` during upgrades. Check the selected organization,
authorized inventory and resource ID before taking further action.
Do not infer ownership, create replacements or retry mutations automatically.
This change leaves guest application HTTP responses untouched.

## Env-var format

`NANOVM_API_TOKENS` is a comma-separated list. Each entry:

```
[org:]token[@role]
```

Examples:

```bash
# Single-tenant deployment — every token lands in the `default` org as Admin.
# This is the legacy shape; existing deployments keep working byte-for-byte.
NANOVM_API_TOKENS=t-legacy-1,t-legacy-2

# Multi-tenant, no explicit roles — everyone is Admin (safe migration path).
NANOVM_API_TOKENS=acme:t-acme,globex:t-globex

# Multi-tenant with role suffixes — the real production shape.
NANOVM_API_TOKENS=acme:t-viewer@viewer,acme:t-dev@developer,acme:t-owner@admin
```

The `@role` separator is deliberately `@` and not `:` — a token secret
containing `:` (e.g. `sk-live:abc123`) used to silently truncate when
the tail happened to match a role name. `@` is not a legal role
character AND is highly unusual inside opaque bearer tokens, so
`sk-live:abc123` parses unambiguously as the full token, and
`sk-live:abc123@admin` unambiguously means "with admin role."

Role names are case-insensitive (`Admin` == `admin` == `ADMIN`).
`viewer` also accepts `readonly` / `read-only`; `developer` also
accepts `dev`. Unknown role tails fall back to `Admin` and are treated
as part of the token, not as a role marker — a typo can't silently
privilege-escalate.

## Backward compatibility

- Tokens without an `@role` suffix default to `Admin`. Existing
  single-tenant deployments migrate zero-config.
- Runtime-issued keys (via `POST /v1/keys`) currently default to
  `Admin` too. A follow-up will accept an optional `role` body field so
  a dashboard-minted "read-only CI token" can be scoped down.
- Auth-disabled dev mode (empty `NANOVM_API_TOKENS`) injects `Admin`
  so every handler stays reachable for local `cargo run`. The
  `nanovm-control-plane` binary refuses to start in auth-disabled
  mode unless `NANOVM_ALLOW_ANONYMOUS=1` is also set (threat-model
  G15); see `docs/threat-model.md`. Library-level users of the
  `router()` + `ApiTokens::default()` combination (unit tests, the
  Java SDK's embedded mock, Testcontainers harnesses that wire the
  router directly) are unaffected.

## What role enforcement does NOT do

- **Resource ownership** (which VMs/snapshots a token may touch) lives
  in `OwnershipMap` at the handler layer. A `Developer` in org A still
  receives `404 not_found` for a VM in org B.
- **Rate limiting** — that's `ForkQuota`, per-token token-bucket.
- **SSO group mapping** — the role field is populated from
  `NANOVM_API_TOKENS` today. SSO integration (Clerk / WorkOS) will
  map IdP group membership to `Role` in a follow-up PR without
  touching this file.
