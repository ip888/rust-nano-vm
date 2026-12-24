# Attack-test review: tenant isolation (2026-12-23)

_Status: internal review summary, authored while preparing nanovm for a
public multi-tenant cloud service. Complements
[docs/threat-model.md](threat-model.md). Written assuming the service
will run untrusted guest workloads from hostile tenants._

This report covers the attack-test sweep done on top of the existing
threat model. It lists what the sweep found, which fixes shipped as
same-day PRs, which risks remain, and a short scope for an independent
external audit before the service onboards paying tenants.

## 1. Scope of the sweep

Attacker scenarios examined:

- **Guest → host** escape via virtio-net, virtio-vsock, virtio-fs,
  the KVM boundary, and host-side handling of guest-controlled bytes.
- **Tenant A → Tenant B** data access via the control plane (VMs,
  snapshots, exec streams, port forwards, tokens, audit log,
  usage data) and via the durable-snapshot store.
- **Unauthenticated network** access to the control plane (auth-off
  mode, token comparison, CORS, rate-limit bypass).
- **Resource exhaustion**: fork storms, virtio-vsock connection spray,
  vmm-ipc framing, exec-stream lifetime, token-mint rate.
- **Secrets at rest and in logs**: runtime token store, audit log,
  tracing fields, env dumps.
- **Guest network egress**: TcpProxy / smoltcp paths, cloud-metadata
  addresses, host loopback.
- **Dependencies**: `cargo deny`, SBOM, signing of releases
  (tracked in Stage 9B).

Out of scope for this sweep (owned elsewhere):

- Seccomp argument-filtering of ioctl/clone/openat/socket + landlock
  (G1, PR #361 et al).
- Jailer rootfs chroot + default-on seccomp (G2, G3, PR #361).
- Snapshot-with-vsock + post-fork entropy injection (G4, PR #363 and
  follow-ups).
- Peer-UID check on vmm-ipc UDS, 404-body unification, rate limit on
  `POST /v1/keys`, audit-log hash chain (G11–G14 — low priority).

## 2. Findings shipped in this sweep

Each finding below has a merged-or-mergeable PR with a regression
test. Public PR titles are kept neutral; concrete exploit paths are
not in PR descriptions or commit messages.

| # | Area | Severity | PR |
|---|------|----------|----|
| G17 | Durable snapshot import did not verify ownership of the source id. A caller could adopt another tenant's exported snapshot and then `fork` / `restore` it, which reveals every byte in guest RAM at snapshot time (secrets, TLS keys, heap). Export was also missing `require_role(Developer)`. | **Critical** | [#370](https://github.com/ip888/rust-nano-vm/pull/370) |
| G18 | Runtime token store and audit log were created under the operator's umask (typically 0644). Plaintext bearer tokens and audit metadata were readable by any other UID on a shared host. | **High** | [#371](https://github.com/ip888/rust-nano-vm/pull/371) |
| G19 | `virtio_vsock::ConnectionTable` had no upper bound on simultaneous host-side connections. A guest could grow the per-VM `HashMap` without limit by spamming `Request` headers with distinct `src_port`. | **High** | [#373](https://github.com/ip888/rust-nano-vm/pull/373) |
| G20 | `Manifest::read_from_dir` did not validate `backing_file` outside the signed path. A host-local tamper could point the unsigned restore at `/etc/passwd` or a sibling tenant's memory image. | **High** | [#376](https://github.com/ip888/rust-nano-vm/pull/376) |
| G21 | CORS layer emitted `Access-Control-Allow-Credentials: true` unconditionally for every allow-listed origin. The API uses the `Authorization` header, not cookies, so the flag was not needed and widened the browser-side attack surface for extensions and XSS on allow-listed origins. | **Medium** | [#377](https://github.com/ip888/rust-nano-vm/pull/377) |
| G22 | `/v1/sandbox/invoke` did not consult the fork quota or dunning checks that `/v1/snapshots/:id/fork` ran. Tenants could bypass tier metering by preferring the sandbox endpoint. | **Medium** | [#378](https://github.com/ip888/rust-nano-vm/pull/378) |

## 3. Residual risks — ranked

Ranked by what an enterprise security review of a public multi-tenant
service would block on. "Blocker" = must fix before onboarding
paying tenants running untrusted workloads. "Launch risk" = must be
mitigated before launch but can be rolled in parallel. "Backlog" =
appears on the risk register but does not block launch.

### Blocker

- **G1 (argument-filtering + landlock).** Seccomp still allows every
  `ioctl`, `clone`, `openat`, `socket`. A VMM-resident arbitrary-code
  primitive (from a guest escape) can open any file the VMM UID can
  read and connect to any socket. Needs:
  - `ioctl` narrowed to the KVM allow-set (Firecracker reference list).
  - `clone` filtered on `CLONE_NEWNS | CLONE_NEWUSER | CLONE_NEWNET`.
  - Landlock ruleset installed alongside seccomp, restricting
    `openat` to the per-VM working directory.
  - Needs real-KVM host validation; owned elsewhere.

- **G2 (per-VM rootfs).** Per-VM UID/GID now drops, but all workers
  share one rootfs view. A VMM-resident attacker can still enumerate
  `/var/lib/nanovm/snapshots/` and read neighbour tenants' snapshot
  files. PR #361 is the rootfs half; needs real-KVM validation.

- **G3 (seccomp default off).** Any operator who forgets
  `NANOVM_SECCOMP=1` runs with no filter. The default must flip
  before public launch; needs the self-hosted KVM CI runner.

### Launch risk

- **G4 completion.** The fork-entropy mechanism is wired but gated
  behind "no-vsock-at-snapshot". Needs either snapshot-with-vsock
  (PR #363 and follow-up) or a VMGenID device. Until that lands,
  tenant guidance (threat-model §6.4) is the contract.

- **Guest network egress policy.** The smoltcp `TcpProxy` terminates
  guest connections on the host side; there is no documented
  allow-list of destinations the guest can reach. Reviewers will ask
  about 169.254.169.254 (cloud metadata) and loopback. The host
  binding posture and an opt-in deny-list of destination CIDRs
  need to be named in the runbook.

- **Snapshot signing coverage.** G10 (HMAC manifest signing) ships,
  but the shared-secret model does not bind a signer identity. A
  keyless-cosign or per-deployment-key asymmetric variant is a
  follow-up.

- **Independent external audit.** See §5.

### Backlog

- G5 (TLS-at-ingress) is documented; not a code change.
- G7 (runtime token persistence for multi-replica) is documented.
- G8 (AppArmor templates) ships; SELinux parity is open.
- G11 (`SO_PEERCRED` on vmm-ipc UDS). Cheap; would land with its own PR.
- G12 (unified 404 body across resource kinds). Oracle narrowed as
  part of G17; residual kind-leak remains.
- G13 (rate-limit on `POST /v1/keys`).
- G14 (audit log hash chain).
- G16 (role floor on read endpoints) — resolved on the mutating surface.
- **Unsigned tracing fields.** The sweep did not find bearer tokens
  landing in tracing output, but a systemic scrub of fields at the
  logging layer would close the class.
- **`O_NOFOLLOW` on backing-file open** — closes the symlink-in-
  snapshot-dir vector when snapshot signing is off.
- **virtio-fs symlink hardening.** virtio-fs is not wired into vm-kvm
  today, so the finding is dormant. Must be fixed before virtio-fs
  ships to production: the host side needs
  `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)` or a
  canonicalize + starts_with(root) guard around every open.

## 4. Fuzz target backlog

In-tree property tests already cover `Manifest::from_json`,
`BackingFileHeader::from_bytes`, and `VsockHeader::from_bytes`. New
fuzz targets to add under `crates/*/fuzz/`:

- `vmm_ipc::framing::read_frame::<Request>` on random bytes
  (defensive — same-host adversary, but cheap to stand up).
- `virtio_fs::body::*::from_bytes` for every FUSE opcode body
  parser, once virtio-fs is wired into the VMM.
- `virtio_net::Header::from_bytes` plus the header-length negotiation.
- `snapshot::Manifest::read_from_dir` against a directory whose
  `manifest.json` is random bytes, to extend the hardening landed in
  G20 to the full read path.
- `control_plane::sandbox::SandboxInvokeRequest` serde (defensive).

## 5. Scope for an independent external audit

Recommended before the first public tenant that is not the operator
themselves. Phased so results are usable even if the engagement is
cut short.

### Phase 1 — Scoping walkthrough (1–2 days)

- Threat-model walkthrough (`docs/threat-model.md`, `docs/
  production-runbook.md`, this report).
- Build-and-run walkthrough so the auditor can reproduce every
  component locally.

### Phase 2 — Primary attack surface (4–6 days)

- Guest → host via KVM ioctls + every virtio device.
- Guest-controlled parsers (manifest, backing-file header, vsock
  header, virtio-fs FUSE bodies if wired by then, vmm-ipc frames).
- Snapshot restore + fork path end-to-end, including unsigned-mode
  and signed-mode variants.
- All `unsafe` blocks in `vm-kvm`, `guest-agent`, `virtio-net::tap`,
  `vm-kvm::vmstate`, `vm-kvm::cgroups`.

### Phase 3 — Control plane and operator (3–4 days)

- Cross-tenant surface: every `/v1/*` handler against the ownership
  model.
- Token lifecycle (mint, persist, revoke, replay after restart).
- Audit log tamper resistance.
- CORS, CSP, headers, metrics scraping, OpenAPI exposure.
- Kubernetes operator SA + CRD surface.

### Phase 4 — Dependencies and build (2–3 days)

- `cargo deny`, SBOM content, release signing.
- Supply chain — pin audit for every workspace dep.
- AppArmor templates in `deploy/apparmor/`.

### Deliverables

- Written report with per-finding severity, reproduction, and fix
  recommendation.
- Public-safe advisory draft for every Critical / High finding.
- Verbal walkthrough with the security lead on remediation
  prioritisation.

### Vendor selection

Not part of this document. A short list of vendors with microVM /
KVM experience is a separate decision; this report does not name
any.

## 6. What the sweep did not cover

- Formal verification of the seccomp filter against the KVM ioctl
  allow-set (requires real-KVM host).
- End-to-end Kubernetes operator attack surface against a shared
  cluster.
- Any live-system or production-URL probing. All testing was local.
- Side-channel timing against the auth middleware beyond spot
  checks (full Spectre-class review is out of scope for an internal
  sweep).

## 7. Change log

- 2026-12-23: initial version. Covers the sweep done on top of the
  2026-12-23 threat model. G17–G22 shipped same day in PRs #370,
  #371, #373, #376, #377, #378.
