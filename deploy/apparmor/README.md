# AppArmor profiles for nanovm

These are **templates**, not a one-click install. They encode the
threat-model.md § G8 mitigation: a second line of defence on top of
the seccomp deny-list (`crates/vm-kvm/src/seccomp.rs`) and the
`readOnlyRootFilesystem` / dropped-capability posture the Helm chart
ships with. The profiles deny writes outside
`/var/lib/nanovm/{snapshots,fleet-snapshots,runtime,audit}/`,
`/var/lib/nanovm/{ownership.sqlite,recovery-state.json,tokens.json}`,
`/var/run/nanovm/`, and `/tmp/` (control plane only); deny mount,
pivot_root, and ptrace; and transition the fleet workers into their
own sub-profile via `Px ->` on the jailer and worker exec rules.

Parser version: the profiles use `network vsock stream`, which
requires AppArmor **parser 3.0 or newer** (Ubuntu 22.04 / Debian 12 /
Fedora 36+). On older hosts the whole profile is rejected with a
parse error — upgrade the parser or strip the `vsock` line before
loading.

Two profiles ship:

| File | Scope |
|---|---|
| `nanovm-control-plane.profile` | The axum control plane. `execve`s the jailer, which `execve`s the worker. |
| `nanovm-vmm-child.profile`     | One per-VM worker. Read-only access to its snapshot image, `/dev/kvm`, and its UDS. |

## Host install (systemd)

```sh
sudo cp deploy/apparmor/nanovm-control-plane.profile \
  /etc/apparmor.d/usr.local.bin.nanovm-control-plane
sudo cp deploy/apparmor/nanovm-vmm-child.profile \
  /etc/apparmor.d/usr.local.bin.nanovm-vmm-child
sudo apparmor_parser -r /etc/apparmor.d/usr.local.bin.nanovm-control-plane
sudo apparmor_parser -r /etc/apparmor.d/usr.local.bin.nanovm-vmm-child
sudo aa-status | grep nanovm
```

Both profiles assume the binaries live at `/usr/local/bin/`. If your
install path differs, edit the `profile ... /usr/local/bin/... { ... }`
header line in each file before `apparmor_parser -r`.

## Kubernetes install

With the Helm chart, set the annotation on the pod template (this
chart targets Kubernetes 1.25+, and the beta annotation form still
works on 1.30 alongside the `appArmorProfile` field):

```yaml
podAnnotations:
  container.apparmor.security.beta.kubernetes.io/nanovm:
    localhost/nanovm-control-plane
```

The profile name must already be loaded into the AppArmor LSM on
every node that may run the pod. Load it with a DaemonSet that
mounts `/etc/apparmor.d/` from a ConfigMap and runs
`apparmor_parser -r` as an init container — the canonical pattern is
documented in [kubernetes.io/docs/tutorials/security/apparmor](https://kubernetes.io/docs/tutorials/security/apparmor/).

On Kubernetes 1.31+ (GA), prefer the typed field; on 1.30 the field
is beta and gated by the `AppArmorFields` feature gate:

```yaml
containers:
  - name: nanovm
    securityContext:
      appArmorProfile:
        type: Localhost
        localhostProfile: nanovm-control-plane
```

The sub-profile `nanovm-vmm-child` is reached via `change_profile` from
the control-plane profile when the jailer execs the worker; no
annotation needed on the Kubernetes side.

## SELinux

A matching SELinux policy is tracked separately. The profiles here
are unsupported on hosts that run SELinux in enforcing mode (RHEL,
CentOS Stream, Fedora); on those, use the dropped-capability +
`seccompProfile.type=RuntimeDefault` posture the chart already
renders, and open a tracking issue.

## What the profiles do NOT replace

- The seccomp filter (`NANOVM_SECCOMP=1`). AppArmor denies path-based
  operations; seccomp blocks syscall numbers. Both are cheap; run both.
- The jailer's cgroup caps.
- Per-tenant UID isolation (G2, tracked elsewhere).

## Testing a change

Any edit to a profile must be followed by `apparmor_parser -r <file>`
on each host that runs the workload; a profile reload is cheap and
non-disruptive. `aa-logprof` (from `apparmor-utils`) walks the dmesg
`AVC` denials and suggests profile additions — useful when adding a
new feature that touches the filesystem in a new place.

Watch for AVC lines:

```sh
sudo dmesg -T | grep DENIED | grep apparmor
```
