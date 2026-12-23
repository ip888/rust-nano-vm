#include <tunables/global>

# nanovm-control-plane — AppArmor profile template
#
# Defence-in-depth on top of the seccomp deny-list in
# crates/vm-kvm/src/seccomp.rs. Scoped to the control-plane process:
# the jailer and the per-VM `nanovm-vmm-child` workers run under their
# own profile (see nanovm-vmm-child.profile) via the `change_profile`
# transition at the bottom of this file.
#
# Install:
#   sudo cp deploy/apparmor/nanovm-control-plane.profile \
#     /etc/apparmor.d/usr.local.bin.nanovm-control-plane
#   sudo apparmor_parser -r /etc/apparmor.d/usr.local.bin.nanovm-control-plane
#   sudo aa-status | grep nanovm-control-plane
#
# On Kubernetes, reference this profile in the pod annotation:
#   container.apparmor.security.beta.kubernetes.io/<container>: \
#     localhost/nanovm-control-plane
# or (Kubernetes 1.30+) in `securityContext.appArmorProfile.type=Localhost`.
#
# Adjust the executable path on the `profile ... {` line if the binary
# lives somewhere other than /usr/local/bin.

profile nanovm-control-plane /usr/local/bin/nanovm-control-plane {
  #include <abstractions/base>

  # --- Filesystem policy --------------------------------------------------
  # Writable state is strictly inside /var/lib/nanovm (the chart's PVC) and
  # the ephemeral emptyDirs at /var/run/nanovm and /tmp. Anything else is
  # read-only — matches the chart's `readOnlyRootFilesystem: true`.
  /usr/local/bin/nanovm-control-plane mr,
  /usr/local/bin/nanovm-jailer        mrix,
  /usr/local/bin/nanovm-vmm-child     mrix,
  /etc/ssl/certs/**                   r,
  /etc/resolv.conf                    r,
  /etc/hosts                          r,
  /etc/nsswitch.conf                  r,
  /etc/passwd                         r,
  /etc/group                          r,
  /usr/lib/**                         mr,
  /lib/**                             mr,
  /lib64/**                           mr,
  /proc/sys/kernel/random/uuid        r,
  /proc/sys/kernel/hostname           r,
  /proc/self/**                       r,
  /proc/[0-9]*/stat                   r,
  /proc/[0-9]*/status                 r,
  /sys/fs/cgroup/**                   r,
  @{PROC}/sys/net/core/somaxconn      r,

  /var/lib/nanovm/                       rw,
  /var/lib/nanovm/snapshots/             rw,
  /var/lib/nanovm/snapshots/**           rwk,
  /var/lib/nanovm/fleet-snapshots/       rw,
  /var/lib/nanovm/fleet-snapshots/**     rwk,
  /var/lib/nanovm/runtime/               rw,
  /var/lib/nanovm/runtime/**             rwk,
  /var/lib/nanovm/audit/                 rw,
  /var/lib/nanovm/audit/**               rwk,
  /var/lib/nanovm/ownership.sqlite       rwk,
  /var/lib/nanovm/ownership.sqlite-*     rwk,
  /var/lib/nanovm/recovery-state.json    rwk,
  /var/lib/nanovm/recovery-state.json.*  rwk,
  /var/lib/nanovm/tokens.json            rwk,
  /var/lib/nanovm/tokens.json.*          rwk,
  /var/run/nanovm/                       rw,
  /var/run/nanovm/**                     rwk,
  /tmp/                                  rw,
  /tmp/**                                rwk,

  # /dev/kvm access for the fleet backend. Remove this line on mock-backend
  # deployments.
  /dev/kvm                            rw,
  /dev/null                           rw,
  /dev/urandom                        r,
  /dev/random                         r,

  # --- Networking ---------------------------------------------------------
  network inet  stream,
  network inet6 stream,
  network unix  stream,
  network unix  dgram,
  network vsock stream,

  # --- Capabilities -------------------------------------------------------
  # The pod drops ALL caps; AppArmor just enforces the same truth. If you
  # need to bind below 1024, grant net_bind_service only — do not relax.
  deny capability sys_admin,
  deny capability sys_module,
  deny capability sys_rawio,
  deny capability sys_boot,
  deny capability mac_admin,
  deny capability mac_override,
  deny capability audit_control,
  deny capability audit_write,

  # --- Syscalls that match the seccomp deny-list -------------------------
  # The seccomp filter is the primary gate; these mounts/namespaces/
  # kexecs/module-loads are called out here so an AppArmor-only
  # deployment (seccomp disabled for a test) still blocks them, and so
  # `aa-status`/`dmesg` audit lines name the right denial when a
  # guest escape attempts them.
  deny mount,
  deny umount,
  deny pivot_root,
  deny ptrace,
  deny capability sys_chroot,
  deny capability sys_ptrace,

  # --- Profile transitions ------------------------------------------------
  # The fleet backend `execve`s `nanovm-jailer`, which then execs
  # `nanovm-vmm-child`. Both inherit the `nanovm-vmm-child` sub-profile
  # (see sibling file). `ix` keeps us in the control-plane profile for
  # anything else that re-execs the same binary (crash-restart).
  signal send set=(term, int) peer=nanovm-vmm-child,
  change_profile -> nanovm-vmm-child,
}
