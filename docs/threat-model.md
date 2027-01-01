# nanovm threat model

_Status: initial draft, 2026-12-23. Covers `rust-nano-vm` as of commit
`cab9c06` (post-Stage 8 Kubernetes operator, pre-Stage 9 security
hardening)._

> **Note (2026-12-27):** the `nanovm-operator` moved to the sibling
> repository [ip888/rust-nano-vm-k8s](https://github.com/ip888/rust-nano-vm-k8s).
> `crates/nanovm-operator/…` paths below now live there; the trust
> boundaries, surfaces and mitigations are unchanged.

This document is written for enterprise security reviewers evaluating
nanovm as a sub-second Java cold-start / fork-many microVM runtime on
Linux + KVM. It describes the trust boundaries, the attackers we
defend against, the mitigations that are actually in the tree today
(with file and line pointers), and — openly — the gaps a reviewer will
want on their risk register. We do not claim mitigations the code
doesn't implement.

Scope: the host-side VMM (`vm-kvm`), the per-VM jailer
(`nanovm-jailer`), the control plane (`control-plane`), the Kubernetes
operator (`nanovm-operator`), the in-guest agent (`guest-agent`), the
host⇄worker IPC (`vmm-ipc`), and the snapshot/restore/fork subsystem
(`snapshot`, `vm-kvm::cow_guest_memory`). Out of scope: the marketing
site (`web/`), the benchmark harness (`api-bench`), and anything
preserved on the `pre-java-pivot` branch.

## 1. Assets

| # | Asset | Why it matters |
|---|---|---|
| A1 | Host kernel + `/dev/kvm` | Shared by every tenant VM. Compromise is total. |
| A2 | VMM process memory | Holds guest RAM mappings, vCPU state, KVM fds, snapshot FDs. |
| A3 | Snapshot backing files | Memory and device state for every booted image. Secrets inside guest RAM live here too. |
| A4 | Control-plane bearer tokens | Grant API access, including `fork` of any snapshot the org owns. |
| A5 | Stripe + Resend secrets | Operator-held in env; billing path only. |
| A6 | Per-tenant guest RAM | Customer data, JIT code, app secrets. |
| A7 | Audit log | Tamper-evident (append-only) record of mutating calls. |
| A8 | Kubernetes RBAC and CRD state | Operator-managed; a compromised operator SA can create privileged pods. |

## 2. Trust boundaries

```
+---------------------+     bearer token     +----------------------+
|  external client    | -------------------> |  control-plane HTTP  |   (B1)
+---------------------+                      +----------+-----------+
                                                        |
                                            vmm-ipc (UDS, JSON frames)  (B2)
                                                        |
                                             +----------v-----------+
                                             | nanovm-vmm-child     |
                                             | (one process per VM) |
                                             +-----+-----+----------+
                                                   |     |
                                       KVM_RUN ioctl    virtio-{net,vsock,fs} (B3, B4)
                                                   |     |
                                             +-----v-----v----------+
                                             |      guest kernel    |
                                             |     guest userland   |   (B5)
                                             +----------------------+

+--------------------+   kube-apiserver TLS   +-----------------------+
|  Kubernetes users  | ---------------------> | nanovm-operator (SA)  |  (B6)
+--------------------+                        +-----------------------+
```

- **B1 — Client ⇄ control plane.** Any HTTP client with a valid bearer
  token. Multi-tenant deployments give each org its own token set via
  `NANOVM_API_TOKENS` or `POST /v1/keys`.
  (`crates/control-plane/src/auth.rs`.)
- **B2 — Control plane ⇄ VMM worker.** Unix-domain socket, JSON frames
  over 4-byte length prefix, no auth on the socket itself. Trust is
  conferred by filesystem permissions and the fact that both ends
  belong to the operator's service user.
  (`crates/vmm-ipc/src/lib.rs`.)
- **B3 — VMM ⇄ guest (KVM boundary).** Kernel enforces vCPU/MMU
  isolation; KVM ioctls are the attack surface for guest escape.
  (`crates/vm-kvm/src/lib.rs`, `crates/vm-kvm/src/seccomp.rs`.)
- **B4 — virtio device boundary.** The VMM implements virtio-net,
  virtio-vsock, and (optionally) virtio-fs on the host side. Every
  descriptor the guest writes into a ring is attacker-controlled input.
  (`crates/vm-kvm/src/virtio_net_dev.rs`, `crates/virtio-*/`.)
- **B5 — Guest kernel ⇄ guest userland.** Standard Linux security
  boundary; the guest's own problem, but relevant when a tenant uses
  root inside the guest.
- **B6 — Kubernetes operator ⇄ cluster.** Operator runs with a
  ServiceAccount that can create the pods it manages. On a shared
  cluster this SA is a lateral-movement vector.
  (`crates/nanovm-operator/src/controller.rs`.)

## 3. Assumed attackers

| ID | Attacker | Capability | In scope? |
|----|----------|------------|-----------|
| T1 | **Malicious guest workload.** A Spring Boot app with an RCE, or a tenant uploading a snapshot built from a hostile image. | Arbitrary code inside the guest, plus the ability to issue any Linux syscall the guest kernel supports. | **Yes — primary.** |
| T2 | **Malicious API tenant.** Has a valid bearer token for org A; tries to touch org B's VMs or snapshots. | Any API call the token authorizes. | **Yes — primary.** |
| T3 | **Unauthenticated network attacker.** Can reach `control-plane`'s HTTP listener. | HTTP requests, no token. | **Yes — primary.** |
| T4 | **Co-tenant on the host.** Another nanovm VM on the same kernel, trying to read neighbouring guest memory, bias scheduling, or escape via a shared device. | Full control of its own guest; no host access. | **Yes — primary.** |
| T5 | **Operator insider.** Operator engineer with shell on the host. | Root or near-root. | **Partially.** We make the blast radius visible (seccomp, audit log), but we do not defend the host from its own operator. |
| T6 | **Kubernetes cluster neighbour.** Another workload on the same cluster trying to steal the operator's SA. | Pod with no nanovm RBAC. | **Yes.** |
| T7 | **Supply-chain attacker on `cargo` deps.** | Can land code into the tree via a crate update. | **Partially** — covered by `cargo-deny` and the planned SBOM / cosign work (Stage 9B sibling PR). |

## 4. Mitigations, by boundary

### 4.1 Client ⇄ control plane (B1)

- **Bearer-token auth.** Every mutating and reading endpoint under
  `/v1/*` is gated by the `require_token` axum middleware. Anonymous
  requests get a 401 before reaching any handler.
  (`crates/control-plane/src/auth.rs:788`.)
- **Org scoping.** The middleware injects the caller's `OrgId` into
  request extensions; handlers compare it to the owner recorded on
  each VM / snapshot and return 404 on cross-org access (not 403, to
  avoid a resource-existence oracle).
  (`crates/control-plane/src/ownership.rs`,
  `crates/control-plane/src/routes.rs`.)
- **RBAC roles.** `Admin` / `Developer` / `Viewer` are enforced at the
  handler level via `require_role`. The checked surface today is:
  - `Admin` — enforced on `POST /v1/keys`, `DELETE /v1/keys/:id`
    (`crates/control-plane/src/keys.rs:79,117`), and billing
    (`crates/control-plane/src/billing.rs:1612`).
  - `Developer+` — enforced on `DELETE /v1/vms/:id`,
    `DELETE /v1/snapshots/:id`, and (added by [PR #351](https://github.com/ip888/rust-nano-vm/pull/351))
    `POST /v1/vms`, `POST /v1/vms/:id/snapshot`,
    `POST /v1/snapshots/:id/restore`,
    `POST /v1/snapshots/:id/fork`, `POST /v1/sandbox/invoke`
    (`crates/control-plane/src/routes.rs`,
    `crates/control-plane/src/sandbox.rs`).
  - All other authenticated endpoints (list, read, exec, health,
    usage, runtime-token listing) are gated only by
    `require_token`; any authenticated role reaches them.
    `Viewer` is the effective floor there. See _G16_ below for
    the history.
- **Runtime-issued tokens.** `POST /v1/keys` mints a 256-bit token
  (`/dev/urandom` → base64url, `nv_` prefix) that is shown once.
  (`crates/control-plane/src/auth.rs:756`,
  `crates/control-plane/src/keys.rs`.)
- **Mutation audit log.** When `NANOVM_AUDIT_LOG` is set, every
  mutating `/v1/*` request is appended as JSONL with a token
  fingerprint (`tok-<first4>-<len>`) — enough to correlate, nothing
  to replay. (`crates/control-plane/src/audit.rs`.)
- **TLS termination.** The control plane itself speaks plaintext
  HTTP; TLS is expected to be terminated at the ingress (Fly, nginx,
  the Kubernetes service). The Helm chart and operator both wire
  this through. _Gap below (G5)._

### 4.2 Control plane ⇄ VMM worker (B2)

- **One VMM process per VM.** `vmm-ipc` exists specifically so each
  VM can live in its own OS process with its own cgroup caps and its
  own seccomp filter, rather than sharing one host-wide VMM.
  (`crates/vmm-ipc/src/lib.rs`.)
- **Per-VM cgroup caps.** The `nanovm-jailer` shim is invoked once
  per VM. Before `execve()`-ing into `nanovm-vmm-child` it creates a
  child cgroup v2 directory, writes `memory.max` and `cpu.max`, and
  attaches itself so the worker and every thread it spawns inherit
  the cap. A fork-bomb or OOM loop inside the guest is contained to
  that cgroup. (`crates/nanovm-jailer/src/lib.rs`.)
- **Length-prefixed JSON framing with 4 MiB cap.** The reader refuses
  oversize frames, so a hostile worker can't spike control-plane
  memory by claiming a 4 GiB payload. (`crates/vmm-ipc/src/framing.rs`.)

### 4.3 VMM ⇄ guest, KVM boundary (B3)

- **Opt-in seccomp-BPF filter.** When `NANOVM_SECCOMP=1` is set, the
  VMM loads a deny-list that kills the process on `execve`,
  `execveat`, `ptrace`, `mount`, `umount2`, `kexec_load`,
  `kexec_file_load`, `init_module`, `finit_module`, `delete_module`,
  `reboot`, `setns`, `unshare`, `chroot`, `pivot_root`,
  `process_vm_readv`, `process_vm_writev`, `bpf`, `add_key`,
  `request_key`, `keyctl`, `perf_event_open`, `swapon`, `swapoff`,
  `migrate_pages`, and `move_pages`. Match action is `KillProcess`
  (SIGSYS → whole thread group reaped).
  (`crates/vm-kvm/src/seccomp.rs`.)
- **No unsafe Rust in the jailer.** `#![forbid(unsafe_code)]` in
  `nanovm-jailer`; `exec()` uses the safe `CommandExt::exec` shim.
  (`crates/nanovm-jailer/src/lib.rs:33`.)
- **Explicit worker binary path.** The jailer does not search `$PATH`
  for `nanovm-vmm-child`; the operator supplies an absolute path at
  deploy time. (`crates/nanovm-jailer/src/lib.rs:68`.)
- **Optional per-VM UID/GID drop.** `nanovm-jailer` accepts
  `--run-as-uid` / `--run-as-gid` and performs `setgid` / `setuid`
  (via `CommandExt`) just before `execve`. When the jailer runs as
  root, Rust's stdlib also clears supplementary groups via
  `setgroups(0, NULL)`. Operators opting into per-VM UIDs must pass
  the kvm group via `--run-as-gid` so the worker can still open
  `/dev/kvm` on a typical `root:kvm 660` device.
  (`crates/nanovm-jailer/src/lib.rs`, `exec_into_worker`.)

### 4.4 virtio device boundary (B4)

- **No vhost-user, no host kernel passthrough.** Every virtio ring is
  handled in Rust in the VMM process, so the blast radius of a
  descriptor bug is the VMM process, not the host kernel.
  (`crates/virtio-queue/`, `crates/virtio-net/`,
  `crates/virtio-fs/`, `crates/virtio-vsock/`.)
- **Smoltcp user-space networking.** With `virtio-net-smoltcp`, the
  guest sees a virtio-net device backed by a user-space smoltcp
  stack; the host side terminates connections at a `TcpProxy` rather
  than a TAP device. This keeps `CAP_NET_ADMIN` out of the VMM.
  (`crates/vm-kvm/src/virtio_net_dev.rs:376`.)
- **Port-forward host ports are reassigned on fork.** When a snapshot
  is forked, each `PortForward` in the net backend has its `host_port`
  reset to 0 so the kernel allocates a fresh ephemeral port; a fork
  cannot squat on the source VM's fixed host listener.
  (`crates/vm-kvm/src/lib.rs:2044-2055`.)

### 4.5 Snapshot + fork (cross-cutting)

- **MAP_PRIVATE on restore.** The snapshot memory image is
  `mmap(MAP_PRIVATE, fd, …)`-ed into every fork. Unmodified pages are
  shared through the kernel page cache; the first guest store CoWs
  into an anonymous page private to that fork. The guests cannot
  observe each other's post-fork writes. The mmap also passes
  `MAP_NORESERVE`, matching vm-memory's anonymous default — no swap
  reservation is held for the full image, so the kernel's OOM
  behaviour under heavy fork-many is the same as for anonymous
  overcommit, not file-backed reservation.
  (`crates/vm-kvm/src/lib.rs:3030-3068`.)
- **Header validation on restore.** The memory image header
  (`BackingFileHeader`) is parsed and validated before the mmap:
  magic, version, `page_size`, `page_count`, and the expected
  `memory_bytes` against the manifest. A foreign or truncated file
  fails loudly. (`crates/vm-kvm/src/lib.rs:3035-3051`,
  `crates/snapshot/src/lib.rs`.)
- **userfaultfd pager is bounds-checked.** `CowPager::handle_fault`
  rejects out-of-range addresses and uses `checked_add` / `checked_mul`
  throughout. (`crates/snapshot/src/runtime.rs:149`.)
- **Snapshot manifest JSON parser is fuzz-tested.**
  `manifest_from_json_never_panics_on_random_input` and
  `backing_header_from_bytes_never_panics_on_random_input` guard
  against parser panics on hostile input.
  (`crates/snapshot/src/lib.rs:843-862`.)

### 4.6 Kubernetes operator (B6)

- **Least-privilege SA.** The operator's ClusterRole grants only the
  verbs the reconciler uses (`get`, `list`, `watch`, `create`,
  `update`, `patch`, `delete` on nanovm CRDs and the Pods / Services
  it owns). (`crates/nanovm-operator/src/controller.rs`,
  `deploy/helm/`.)
- **CRD validation.** The CRD applies OpenAPI schema validation at
  the apiserver before the controller sees a spec.
  (`crates/nanovm-operator/src/crd.rs`,
  `crates/nanovm-operator/src/validate.rs`.)

## 5. Seccomp filter audit — what the code actually does

This section is a line-by-line walk-through of the filter in
`crates/vm-kvm/src/seccomp.rs`, which the coordinator asked us to
audit specifically rather than describe at marketing level.

### 5.1 Scope

- **Deny-list, not allow-list.** The filter matches only the syscalls
  listed in `denied_syscalls()`; everything else — including
  `ioctl(KVM_RUN)`, `mmap`, `futex`, `read`, `write`, `sendto`,
  `recvfrom` — is allowed.
- **Match action: `SeccompAction::KillProcess`.** The kernel delivers
  `SIGSYS` and reaps the whole thread group, not the POSIX process
  group. Other VMs on the host are not affected.
- **Mismatch action: `SeccompAction::Allow`.** Deny-list semantics
  require this.
- **Install point.** `KvmHypervisor::new` calls `install_default_filter`
  iff `env_opts_in()` returns true, i.e. `NANOVM_SECCOMP=1`. Any other
  value (unset, `0`, `true`, `yes`) leaves the filter off. Install
  site: `crates/vm-kvm/src/lib.rs:889-891`; filter definition and
  opt-in helper: `crates/vm-kvm/src/seccomp.rs:111,142`.
- **Target architecture is resolved at compile time.** `target_arch()`
  returns `TargetArch::x86_64` or `TargetArch::aarch64` under `cfg`.
  Installing the wrong architecture's filter is prevented at build
  time, not at runtime. (`seccomp.rs:77-92`.)

### 5.2 Denied syscalls, and why each matters

| # | Syscall | Attack it blocks |
|---|---|---|
| 1 | `execve` | Pivot into another binary after a guest-escape primitive. |
| 2 | `execveat` | Same, via fd. |
| 3 | `ptrace` | Debugger-based pivot into adjacent VMM processes. |
| 4 | `mount` | Mount a hostile overlay over the host rootfs. |
| 5 | `umount2` | Tamper with existing mounts. |
| 6 | `kexec_load` | Load a replacement kernel. |
| 7 | `kexec_file_load` | Same, via fd. |
| 8 | `init_module` | Load a kernel module. |
| 9 | `finit_module` | Same, via fd. |
| 10 | `delete_module` | Unload a defensive module (e.g. an LSM hook). |
| 11 | `reboot` | Restart the host. |
| 12 | `setns` | Join another process's namespace. |
| 13 | `unshare` | Create a new namespace to escape from. |
| 14 | `chroot` | Pivot the rootfs view. |
| 15 | `pivot_root` | Same, stronger form. |
| 16 | `process_vm_readv` | Reach into another process's memory. |
| 17 | `process_vm_writev` | Write another process's memory. |
| 18 | `bpf` | Install an eBPF program into the host kernel. |
| 19 | `add_key` | Add a key to the kernel keyring. |
| 20 | `request_key` | Request a key from the kernel keyring. |
| 21 | `keyctl` | Manipulate kernel keyring entries. |
| 22 | `perf_event_open` | Sampling-based introspection / side channels. |
| 23 | `swapon` | Enable a swap area. |
| 24 | `swapoff` | Disable a swap area. |
| 25 | `migrate_pages` | Force NUMA page migration. |
| 26 | `move_pages` | Move pages across NUMA nodes. |

Entries 16–26 were added as defence-in-depth in PR #350. They do
not close G1 — that still needs argument-level filtering of the
syscalls listed in §5.3 — but they narrow what a VMM-resident
attacker can do with the surface the filter already covers.

### 5.3 What the filter does NOT cover (by design or as a gap)

- `ioctl` is not argument-filtered. Firecracker narrows `ioctl` to a
  small KVM-only set; we currently allow every `ioctl`. _See G1._
- `clone` / `clone3` are allowed. The VMM legitimately needs them for
  worker threads, but a guest-escape primitive could use them to
  spawn further threads inside the VMM. Argument-level filtering on
  `CLONE_NEWNS` / `CLONE_NEWUSER` is a reasonable future step. _See G1._
- `openat` is allowed. A guest-escape primitive can therefore read any
  file the VMM's UID can read — including snapshot images of sibling
  tenants on the same host, unless the jailer was launched with
  `--run-as-uid=<per-VM UID>`. _See G1 (landlock) and G2 (per-VM
  UID)._
- `socket` / `bind` / `connect` are allowed. The VMM needs them for
  vsock and for the smoltcp proxy; argument filtering is possible in
  principle but not yet implemented.

### 5.4 Operational notes

- The filter is **off by default**. Every deployment that relies on
  it must set `NANOVM_SECCOMP=1`. The Helm chart passes it through
  from `values.yaml.security.seccomp.enabled`. _See G3._
- Multiple `install_default_filter` calls stack — the second filter
  layers under the first per the kernel's seccomp semantics. Idempotent
  at startup; safe for test harnesses that re-initialize the
  hypervisor.
- The filter is **not** installed by `nanovm-jailer` — the jailer
  does cgroups and `execve`, nothing else. The VMM installs its own
  filter after opening `/dev/kvm` and before entering the vCPU loop.

## 6. Snapshot forking and shared secrets / randomness

The fork-many design is the product's headline feature. It also
creates a specific class of security risk that enterprise reviewers
will ask about: **everything baked into the snapshot's memory image is
identical in every fork until the fork writes to it.**

### 6.1 What is actually shared

- **All guest RAM pages that the fork has not yet written.** This is
  the `MAP_PRIVATE` mapping of the backing file. The kernel keeps one
  physical copy in the page cache; every fork's page tables point at
  it until the first store on that page, at which point the kernel
  clones the page into an anonymous page private to the fork. See
  `cow_guest_memory` in `crates/vm-kvm/src/lib.rs:3023-3065`.
- **All virtio device state captured in the snapshot.** Ring indices,
  negotiated features, and in-flight-at-snapshot descriptors. Each
  fork gets its own device instance object but identical starting
  state.
- **All kernel state visible via guest RAM.** This includes `/proc`
  values that happen to be cached in guest page cache at snapshot
  time.

### 6.2 What this means for secrets and randomness

Anything that was in guest RAM at snapshot time is byte-identical in
every fork of that snapshot, until a specific fork overwrites the
page:

- **TLS session keys / long-lived connection state.** A snapshot
  taken after the JVM has established an outbound TLS session will
  carry that session's keys. Every fork starts with the same session.
  Reviewers should assume the snapshot author's threat model is "no
  live outbound TLS sessions at snapshot time" and validate it.
- **Application secrets loaded at startup.** Spring's property
  sources, Micronaut config beans, Quarkus runtime config — all are
  materialised in heap before snapshot. Secrets that are supposed to
  be different per tenant (per-fork) must be refreshed after fork, or
  not be present in the snapshotted heap.
- **PRNG state.** The guest kernel's entropy pool and any userspace
  PRNG (`java.util.Random`, `SecureRandom` instances already seeded,
  OpenJDK's hashes seeded at startup) are frozen at snapshot time.
  Every fork reads the same next byte from a seeded PRNG until it
  reseeds. The guest kernel's RNG itself usually reseeds from
  interrupts and hardware entropy quickly after resume — but on an
  idle fork it may not, and the first few `/dev/urandom` reads after
  fork can match across forks.

### 6.3 What we do about it today

- **We document the issue.** This section is the first version.
- **We do not inject post-fork entropy.** There is no mechanism
  today — e.g. a vsock trigger that writes to the guest RNG via
  `RNDADDENTROPY` on restore — that distinguishes the entropy state of
  two forks. This is a known gap. _See G4._
- **We do not re-roll in-memory session keys.** The guest has to do
  that itself, or its author has to avoid snapshotting a
  heap with live keys.

### 6.4 Recommended tenant practice (until G4 lands)

- Snapshot before the application establishes outbound TLS, not after.
- Keep per-tenant secrets out of the snapshotted heap; fetch them
  post-fork over vsock from a per-tenant secret broker.
- Treat the guest kernel RNG as "may be identical for the first few
  milliseconds after fork" and avoid generating long-lived keys in
  that window.

## 7. Known gaps, by severity

Scored on reviewer impact, not exploitability. "High" means we expect
an enterprise security review to block procurement until it is
addressed; "Medium" means it will appear in the risk register but not
block; "Low" is hygiene.

### High

- **G1 — Seccomp filter does not argument-filter `ioctl`, `clone`,
  `openat`, `socket`.** _Partial — argument filtering still open._
  A guest escape that produces a VMM-resident arbitrary-code
  primitive is contained by the deny-list only for the specific
  pivot syscalls above. A sophisticated adversary with
  arbitrary-code inside the VMM can still open files the VMM UID
  can read (including sibling snapshot images) and open sockets.
  Mitigation plan: narrow `ioctl` to the KVM set, filter
  `clone(CLONE_NEWNS|…)`, and restrict `openat` to a per-VM
  working directory via a landlock ruleset installed alongside the
  seccomp filter.

  _Status as of PR #350:_ the deny-list was extended as
  defence-in-depth to also refuse `bpf`, `add_key`, `request_key`,
  `keyctl`, `perf_event_open`, `process_vm_readv`,
  `process_vm_writev`, `swapon`, `swapoff`, `migrate_pages` and
  `move_pages`. `userfaultfd` is deliberately kept allowed (the
  snapshot CoW pager uses it) and a regression test guards that.
  The argument-level filtering that actually closes G1 still
  needs a real-KVM host to validate the `ioctl` allow-set before
  it ships.
- **G2 — The VMM UID is the operator's service UID, not a per-VM
  UID.** _Addressed in code (#350 + #361); operator work still
  needed to deploy it._ The jailer did not drop privilege to a
  per-VM UID or chroot the worker, so every VMM on the host
  shared one Unix identity. Mitigation plan: run each
  `nanovm-vmm-child` under a dynamic UID (DynamicUser= under
  systemd, or a user-namespace shim in the jailer) and `chroot`
  or `pivot_root` into a per-VM rootfs. The seccomp filter
  currently blocks `chroot`/`pivot_root` for the VMM, so the
  jailer has to do this before the filter is installed.

  _Status as of PRs #350 + #361:_ `nanovm-jailer` accepts
  `--run-as-uid` / `--run-as-gid` / `--chroot-dir` and performs
  `chroot(2)` then `setgid`/`setuid` before `execve`. When the
  jailer runs as root, Rust's stdlib also calls
  `setgroups(0, NULL)` so the worker loses the operator's
  supplementary groups. A known consequence is that the worker
  loses membership in the `kvm` group — operators must pass the
  kvm group via `--run-as-gid` on a typical `root:kvm 660
  /dev/kvm`. The chroot is `chroot(2)`, not `pivot_root(2)`;
  combined with the UID drop (which strips `CAP_SYS_CHROOT`
  from the worker) this closes the "worker reads sibling
  snapshots by path" half of G2. Full mount-namespace isolation
  (`CLONE_NEWNS` + `pivot_root`) is a separate follow-up.
- **G3 — Seccomp is off by default.** _Still open — pending
  real-KVM validation._ Every operator must remember to set
  `NANOVM_SECCOMP=1`. Mitigation plan: flip the default to `on`
  in the next minor release; keep an explicit `NANOVM_SECCOMP=0`
  escape hatch for the KVM feature test matrix.

  _Status as of PR #350:_ not flipped. The expanded deny-list
  has not been exercised against a real KVM boot + restore +
  fork, and landing the default-flip without that run risks a
  wrong-filter kill in production. The flip will come in a
  follow-up PR once the self-hosted KVM runner is in place.
- **G4 — No post-fork entropy injection and no post-fork
  secret-rotation hook.** _Status: **kernel randomness mitigated;
  userspace SecureRandom reseed window documented below** (moves
  to Medium)._ The mechanism landed in [PR #352](https://github.com/ip888/rust-nano-vm/pull/352):
  vsock RPCs `ReseedEntropy` + `NotifyFork`; guest-agent writes
  host-sourced entropy into `/dev/urandom` and forces a CRNG
  reseed via `RNDRESEEDCRNG`; atomic `/run/nanovm/fork_id` update
  for userspace PRNG re-seeding.
  [PR #363](https://github.com/ip888/rust-nano-vm/pull/363) lifted
  the `snapshot()` refusal for a **quiescent** vsock device:
  snapshot captures `MmioTransport` register state and listener
  ports to `vsock.json`, restore rebuilds `VsockBackend` from it,
  and the `post_fork_reseed` hook now actually runs on forks of
  such snapshots. The common "boot → snapshot before the agent
  connects → fork" path is covered end-to-end.
  **Fail-closed seal:** `VmConfig::require_fork_entropy_seal`
  defaults to `true`, so a `restore()` whose `ReseedEntropy` +
  `NotifyFork` RPCs do not complete tears the VM down and
  surfaces a `VmError::Backend("post-fork entropy seal failed…")`,
  so no caller can interact with — exec into, read from — a
  fork whose seal did not land. Note this does not shrink the
  pre-seal window itself: the vCPU is spawned before the reseed
  runs, so the guest kernel and any init that races the agent's
  vsock connect can still observe pre-snapshot bytes until the
  RPCs land. Narrowing that window is the job of the planned
  VMGenID virtio-mmio device (zero-RTT kernel-CRNG reseed) and
  of the `java-fork-hook` for userspace PRNGs. The opt-out
  (`false`) is for lab harnesses only and is logged loudly. See
  **No-vsock case** below for the second fail-closed arm added in
  PR #429.

  **No-vsock case (PR #429).** Before PR #429 the seal was
  silently a no-op when the VM config carried no `vsock_cid`:
  `runtime.vsock` was `None`, the `post_fork_reseed` call was
  gated behind `if let Some(backend) = runtime.vsock.clone()`
  and skipped, and `restore()` happily returned a running fork
  whose `/dev/urandom` and `fork_id` still held the snapshot's
  state. The default `require_fork_entropy_seal = true` therefore
  promised something the engine did not deliver. Since PR #429
  the engine refuses this configuration: if the seal is required
  and no vsock channel is configured, `restore()` returns a
  `VmError::Backend` naming `vsock_cid` and the opt-out, and no
  VM is inserted into `inner.vms`. The regression is covered by
  `restore_fails_closed_when_vsock_is_not_configured` and the
  opt-out path by `restore_succeeds_without_vsock_when_seal_is_opted_out`
  in `crates/vm-kvm/tests/g4_fork_entropy_seal_boot.rs`. The
  control-plane `POST /v1/vms/:id/snapshots/:snap/restore` still
  accepts `vsock_cid` as optional but keeps
  `require_fork_entropy_seal: true`, so a request that omits the
  CID is refused by the engine rather than silently reseed-less.

  **What is proven and what is unproven.** The fail-closed half
  of the seal is exercised by `crates/vm-kvm/tests/g4_fork_entropy_seal_boot.rs`
  (`restore_fails_closed_when_post_fork_reseed_cannot_land`).
  The happy-path half — that two forks of the same snapshot see
  different `/dev/urandom` bytes — is **unproven on main
  today**: slice-1 of Option A still refuses `snapshot()` on a
  VM with a live vsock connection (`virtio_vsock::VsockDevice::is_quiescent`
  returns false when the agent is connected), so the acceptance
  check cannot run end-to-end. The matching cargo test case is
  `#[ignore]`-gated with that reason and also panics on the
  slice-1 refusal, so neither a default run nor an explicit
  `--ignored` run can read as a passing proof.

  **Blast radius for cloud use.** The quiescence requirement
  previously blocked the warm-sandbox fork flow (snapshot a VM
  whose agent is connected and serving exec RPCs, then fork off
  that snapshot): the agent connects on boot and kept the vsock
  table non-empty, so no post-boot `POST /v1/vms/:id/snapshot`
  on such a VM succeeded. **Option A slice 2** now takes the
  Firecracker-style path (see `docs/vsock-snapshot-design.md`):
  at snapshot time the host closes live vsock connections, keeps
  listeners, and queues `VIRTIO_VSOCK_EVENT_TRANSPORT_RESET`
  into the event queue (queue 2); on restore the host delivers
  that event before the vCPU runs, the guest agent sees its
  session end, re-enters the reconnect loop added by PR #385 and
  re-establishes the control connection in the fork. The
  quiescence check is correspondingly narrowed — it still rejects
  pending host→guest packets or interrupts, but no longer
  requires the connection table to be empty. Snapshotting a warm
  sandbox with a connected agent therefore succeeds end-to-end
  on main, up to proof on real KVM (see below).
  **Remaining gap:** a VMGenID virtio-mmio device is still a
  planned follow-up as defence in depth, so the kernel-CRNG half
  of G4 has a zero-RTT path independent of the agent, and the
  Java fork hook covers in-process generators that do not
  re-read the OS CRNG per draw. See `docs/fork-entropy-design.md`
  for the full design. Section 6.4 remains the tenant contract
  until both land and are verified on real KVM.

  **Real-KVM proof (2026-12-27).** The verifier
  `tools/java-rootfs-entropy-probe-verify.sh` on main `5b62eab`
  returned exit 0 against the entropy-probe initramfs. sha1prng
  first 16 hex digits: initial `4f56e1b930b46fe2`, fork 2
  `275f8b0b52ecb385`, fork 3 `7bbadddbe338d92a`; the default
  (NativePRNG) provider also differs in each fork. All 23 forks
  of the timing run were reseeded without error. The kernel
  half of G4 (fresh `/dev/urandom` + fresh `fork_id` per fork,
  fail-closed when absent) is verified end-to-end.

  **Userspace SecureRandom reseed window (open).** The engine
  opens port-forward listeners **immediately after**
  `post_fork_reseed` succeeds (`vm-kvm/src/lib.rs:2738-2747`),
  i.e. once `/dev/urandom` is fresh and `/run/nanovm/fork_id`
  has been updated. The Java hook (`clients/java-fork-hook`) is
  guest-side and polls `/run/nanovm/fork_id` every 50 ms (the
  starter's default, `nanovm.fork-hook.poll-interval`), then
  runs `SecureRandomReseeder` across every registered
  `SecureRandom` bean. Real-KVM measurement on 2026-12-27 showed
  the probe's `tag=fork` lines arrive **150-300 ms after**
  `fork_id updated`. That is the window during which:

  - **`NativePRNG` is not safe inside this window.** OpenJDK's
    `sun.security.provider.NativePRNG` (same code path in JDK 11,
    17, 21, 23) does **not** read `/dev/urandom` on every
    `nextBytes()` call. It keeps a `nextBuffer` of
    already-drawn bytes with `MAX_BUFFER_TIME = 100` ms (see
    `NativePRNG.RandomIO.ensureBufferValid`, [OpenJDK
    jdk21u/src/java.base/unix/classes/sun/security/provider/NativePRNG.java](https://github.com/openjdk/jdk21u/blob/master/src/java.base/unix/classes/sun/security/provider/NativePRNG.java)),
    and each call XORs those buffered bytes with the output of
    an internal SHA1PRNG `mixRandom` seeded once at init. A
    snapshot taken while that buffer still has bytes gives every
    fork the same buffer *and* the same `mixRandom` state, so the
    first `nextBytes()` call in two forks within ~100 ms of the
    last parent call returns **identical** output. After
    `ensureBufferValid()` next re-reads `/dev/urandom` the bytes
    diverge (kernel is reseeded), but the mixer stays shared
    until the hook runs.
  - `SHA1PRNG` and `DRBG` are no better: they hold the parent's
    in-memory state until the ForkListener fires. Two forks with
    the same provider share RNG state for up to ~300 ms.

  Net effect: for the first few hundred ms post-fork, **any**
  Java `SecureRandom` on this engine can emit duplicates between
  forks if the application serves a request and derives a secret
  from it. The reseeder's own `setSeed(fresh)` call fixes
  NativePRNG's `mixRandom` via `getMixRandom().engineSetSeed`,
  but that fix only lands after the hook runs.

  **Outgoing work without a port.** The port-proxy gate below
  only covers inbound HTTP. A scheduled task that runs during
  the window (e.g. a `@Scheduled` cron that mints an API token
  and pushes it to a queue, a `CommandLineRunner` that refreshes
  a credential, a dependency's startup hook that generates a
  pairing secret) also sits inside the window and is **not**
  gated by the port. Applications that emit secrets to the
  outside before `ApplicationReadyEvent` + the `ForkListener`
  has run must handle that themselves — either register a
  `ForkListener` that blocks the outgoing call on reseed
  completion, or choose a reseed-gated code path.

  **Mitigation guidance for application authors** (mirrored in
  `clients/java-fork-hook-spring-boot-starter/README.md`):
  until the port-proxy gate ships, register an application
  `ForkListener` that holds request handling until
  `SecureRandomReseeder` has run; the starter's
  `nanovm.fork-hook.poll-interval` can also be shortened for a
  tighter (but non-zero) window. Choosing a specific provider
  is **not** a mitigation here — see the NativePRNG note above.

  **Planned closure (release blocker).** The honest fix is to
  gate the host-side port-forward bind on a guest-side
  `FORK_HOOK_DONE` RPC (new), so port proxies only come up after
  the Java hook (or the guest-agent equivalent for non-JVM
  workloads) confirms userspace reseeding completed, with a
  fail-closed timeout. `VmConfig` grows an `expect_fork_hook`
  flag: `true` is the default for tenants that have a hook
  (ports wait + fail closed on timeout); `false` lets a workload
  without a hook still start (ports open after the kernel
  reseed, as today). The VMGenID virtio-mmio follow-up remains
  planned for the kernel half as defence-in-depth.

  **Deferred proofs.** First-HTTP-200 latency on the safe-fork
  route is still unmeasured: `nanovm-jvm-bench` has no virtio-net
  or port-forward wiring today. Adding a minimal HTTP probe
  through the port proxy is tracked separately so the measurement
  comes from the production path, not a synthetic agent-only
  loop. See "Verify real KVM on the laptop" for the standing
  laptop checks (the agent reconnect after TRANSPORT_RESET is
  also covered there).
- **G15 — Auth-off mode grants anonymous callers `Admin`.**
  _Status: **RESOLVED** by [PR #351](https://github.com/ip888/rust-nano-vm/pull/351) (merged 2026-12-23)._
  When `NANOVM_API_TOKENS` is empty (common for local dev, and the
  default for a freshly-deployed Helm release that has not yet been
  configured), the `require_token` middleware falls through without
  requiring a header and injects
  `OrgId::default_org()` plus `Role::default_for_legacy()` —
  which is `Role::Admin`. Every endpoint, including `POST /v1/keys`,
  `DELETE /v1/snapshots/:id`, and the billing portal, is reachable
  by unauthenticated traffic until the operator sets the env var.
  (`crates/control-plane/src/auth.rs:800-808`.) The behaviour is
  _documented_ ("useful for local dev; production deployments must
  set `NANOVM_API_TOKENS`") but an enterprise reviewer will still
  class it as a dangerous default. **PR #351** has
  `nanovm-control-plane` refuse to start when `NANOVM_API_TOKENS` is
  empty unless `NANOVM_ALLOW_ANONYMOUS=1` is also set, and wires the
  Helm chart to emit that flag only on the explicit opt-in
  `config.apiTokens: "NONE"` shape. Library users of `router()` are
  unchanged (unit tests, embedded harnesses).

### Medium

- **G5 — Control plane speaks plaintext HTTP; TLS is deployer-owned.**
  Fine for the Fly / Kubernetes + ingress deployment the Helm chart
  defaults to, but reviewers will ask about edge cases.
  **Status (2026-12-23):** documented. The contract the control plane
  assumes of the TLS front end — protocol floor, cipher allow-list,
  HSTS, plaintext redirect, mTLS option, and a worked
  ingress-nginx example — now lives in
  [production-runbook.md § TLS and ingress contract](production-runbook.md#tls-and-ingress-contract).
  Changing the default to terminate TLS inside the control plane
  would break the Fly and ingress deployment patterns already in use,
  so this stays an opt-in deployment responsibility rather than a
  code change.
- **G6 — Bearer-token comparison is a `HashMap` lookup, not a
  constant-time compare.**
  _Status: **RESOLVED** by [PR #351](https://github.com/ip888/rust-nano-vm/pull/351) (merged 2026-12-23)._
  `HashMap<String, TokenEntry>` is keyed by
  the plaintext token. Standard-library `HashMap` uses SipHash with
  a per-process random key, which is already resistant to
  cache-/time-based key-guessing over the network, so we don't
  consider this exploitable today. **PR #351** replaces the
  `HashMap::get` lookup with a linear scan over the configured set
  using `subtle::ConstantTimeEq`. The scan walks every entry
  unconditionally (no early `break` on match), so response-time
  variance reveals neither a shared prefix nor the set size. The
  `id_to_token` map stays HashMap-keyed by the public `TokenId`
  (no secret in the key).
- **G7 — Runtime tokens are in-memory only unless
  `NANOVM_TOKEN_STORE_PATH` is set.** A single-replica restart drops
  every runtime token. The persistence shim exists; multi-replica
  needs a shared store. **Status (2026-12-23):** documented. The
  chart's default `config.tokenStorePath` points at the RWO state
  volume so single-replica restarts no longer drop tokens; the
  chart's `NOTES.txt` prints a security warning when the operator
  sets `replicaCount > 1` without first wiring a shared store
  (ReadWriteMany PVC, S3-backed sidecar mount, or an external
  database), because the chart cannot infer the operator's shared
  storage choice and refuses to render one by default. Multi-replica
  deployments that mint tokens at runtime must still set
  `NANOVM_API_TOKENS` (preprovisioned) or point every replica at
  the same backing store.
- **G8 — No AppArmor / SELinux profile is shipped.** Defence-in-depth
  on top of seccomp + cgroups.
  **Status (2026-12-23):** AppArmor templates shipped under
  [`deploy/apparmor/`](../deploy/apparmor/): one profile for the
  control plane and a `change_profile`-reached sub-profile for the
  per-VM worker. Both deny `mount`, `umount`, `pivot_root`, `ptrace`,
  and every filesystem write outside
  `/var/lib/nanovm/{snapshots,fleet-snapshots,runtime,audit}/`,
  `/var/run/nanovm/`, and `/tmp/`. The profiles are not auto-applied
  — on bare metal the operator loads them with `apparmor_parser`;
  on Kubernetes they are referenced via the beta annotation or
  (1.30+) `securityContext.appArmorProfile.type=Localhost`. SELinux
  equivalent is still a gap; tracked in
  [`deploy/apparmor/README.md`](../deploy/apparmor/README.md).
- **G9 — No SBOM in release artefacts yet; no cosign-signed images.**
  Tracked by the Stage 9B sibling PR ("Add signed releases with
  SBOMs"); listed here for cross-reference.
- **G10 — Snapshot images are not integrity-signed.** The
  `BackingFileHeader` has a magic and a size check; there is no
  cryptographic integrity. A host-local attacker could replace a
  snapshot file and the VMM would restore it.
  **Status (2026-12-23):** opt-in HMAC-SHA256 signing shipped. When
  `NANOVM_SNAPSHOT_SIGNING_KEY` (base64, ≥ 32 bytes) is set, the
  `SnapshotStore` put path signs the manifest over the canonical
  JSON and the memory image's SHA-256, and the get path verifies
  both in constant time, failing closed on a missing signature.
  Fields live on `Manifest` (`memory_cow_sha256`, `signature`) with
  serde defaults, so older unsigned snapshots parse unchanged for
  deployments that have not opted in. See
  [`crates/snapshot/src/signing.rs`](../crates/snapshot/src/signing.rs)
  and
  [`signed-releases.md § Snapshot manifest signing`](signed-releases.md#snapshot-manifest-signing).
  A keyless cosign or per-deployment-key asymmetric variant is still
  a follow-up — the shared-secret HMAC closes the host-local-tamper
  case but does not bind the signer's identity.

### Low

- **G11 — Worker socket peer identity.** Fleet launches pass the
  orchestrator's effective UID through the jailer. Before processing
  any frames, the worker requires the kernel-reported peer UID to
  match. Missing credentials or a mismatch terminate that worker.
  Deploy fleet, jailer and worker together. Older components may reject
  the new flag. Standalone launches must set `--expected-peer-uid`
  explicitly. Retain private socket directories and per-service accounts.
  This check cannot distinguish processes running under the same UID.
- **G12 — Control-plane resource lookup errors.** An unknown VM,
  an unknown snapshot and a VM or snapshot owned by another organization
  produce the same HTTP 404 JSON error. The server can log a diagnostic
  code at debug level. Role checks still return 403. The guarantee covers
  the resource error envelope only. Guest HTTP responses, unmatched routes,
  timings and transport errors are separate. See [migration notes](rbac.md#resource-errors).
- **G13 — Administrative write limits.** Each control-plane process
  shares a token bucket per organization across key issuance and
  revocation. Both operations check the administrator role first.
  The default sustained rate is one write per second. The default
  burst is the greater of five or the rate rounded up. Configure
  `NANOVM_ADMIN_RPS` and `NANOVM_ADMIN_BURST` explicitly for other
  workloads. Setting either to zero disables this limit. Use a shared
  limiter for fleet-wide enforcement. Excess requests receive HTTP 429,
  `admin_rate_limited` and a `Retry-After` delay in seconds.
  Rejections still generate audit events. Size the audit sink separately.
- **G14 — The audit log is append-only to a local file but has no
  hash-chain.**
  _Status: **RESOLVED** by [PR #375](https://github.com/ip888/rust-nano-vm/pull/375)._
  Every record appended by `AuditLog::append` is now stamped with
  `seq` (monotonic, resumed across restarts), `prev_hash`
  (sha256 hex of the previous record), and `hash` (sha256 hex of
  the current record with `seq` + `prev_hash` baked in). The
  public helper [`control_plane::verify_audit_chain`] walks a log
  file and returns the one-based line number of the first break —
  rewriting, deleting, or reordering any past record is detected
  by any later verifier.
  Streaming to the SIEM sink remains the complementary off-host
  defence for a compromised local-root case.
- **G16 — RBAC floor is implicit.**
  _Status: **RESOLVED** by [PR #351](https://github.com/ip888/rust-nano-vm/pull/351) (merged 2026-12-23)._
  `require_role` is called on the
  admin and developer surfaces (see §4.1) but not on the rest of
  the `/v1/*` tree, so there is no explicit "Viewer or higher"
  gate. The effect is that any authenticated token reaches
  `fork` / `sandbox invoke` / VM create / snapshot create, which is
  the intended policy today — but if a role lower than `Viewer` is
  ever added, or the middleware is accidentally replaced with a
  shim that forgets to inject the role, the gap is silent. **PR
  #351** adds `require_role(Role::Developer)` to `POST /v1/vms`,
  `POST /v1/vms/:id/snapshot`, `POST /v1/snapshots/:id/restore`,
  `POST /v1/snapshots/:id/fork`, and `POST /v1/sandbox/invoke` —
  raising the floor to `Developer` on routes that execute guest
  code or allocate backend resources, matching the role
  descriptions in `docs/rbac.md`.

## 8. Items we deliberately do NOT treat as mitigations

- "Running under a non-root UID." Operators often do this; the jailer
  does not enforce it, so we don't claim it.
- "SELinux / AppArmor on the host." Deployment detail, not shipped by
  us; see G8.
- "Separate hosts per tenant." A customer can deploy that way, but
  then they're not using fork-many.

## 9. Change log

- 2026-12-23: initial draft; covers the tree at `cab9c06`. Gaps G1–G14
  listed for Ihor to plan Stage 9B follow-up fixes.
- 2026-12-23: PR #350 lands the first slice of G1 (defence-in-depth
  deny-list additions) and G2 (per-VM UID/GID in the jailer). G1's
  argument-level filtering, G2's rootfs isolation, and G3's
  default-on flip are still open and need a real-KVM host to
  validate.
- 2026-12-24: PR #361 adds `--chroot-dir` to the jailer; together
  with #350 this covers G2 in code. Operators still have to
  build the per-VM rootfs and allocate UIDs.
- 2026-12-23: G6 (constant-time token compare), G15 (fail-closed on
  empty `NANOVM_API_TOKENS`) and G16 (`Developer` floor on the mutating
  route set) **resolved** by [PR #351](https://github.com/ip888/rust-nano-vm/pull/351)
  (merged 2026-12-23).
