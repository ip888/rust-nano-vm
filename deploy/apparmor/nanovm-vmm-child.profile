#include <tunables/global>

# nanovm-vmm-child — AppArmor profile template
#
# Scoped to a single per-VM worker process. Transitioned into from the
# control-plane profile when `nanovm-jailer` execs the worker. The
# worker needs `/dev/kvm`, its per-VM Unix socket under
# `/var/run/nanovm/`, and read-only access to the snapshot backing file
# it was told to restore from; it needs no other filesystem writes.
#
# Install:
#   sudo cp deploy/apparmor/nanovm-vmm-child.profile \
#     /etc/apparmor.d/usr.local.bin.nanovm-vmm-child
#   sudo apparmor_parser -r /etc/apparmor.d/usr.local.bin.nanovm-vmm-child

profile nanovm-vmm-child /usr/local/bin/nanovm-vmm-child {
  #include <abstractions/base>

  /usr/local/bin/nanovm-vmm-child     mr,
  /usr/lib/**                         mr,
  /lib/**                             mr,
  /lib64/**                           mr,
  /etc/ssl/certs/**                   r,

  # --- /dev/kvm and entropy ---------------------------------------------
  /dev/kvm                            rw,
  /dev/null                           rw,
  /dev/urandom                        r,
  /dev/random                         r,

  # --- Snapshot backing files (read-only mmap) --------------------------
  # Writes happen via the control plane's `put` paths, never from the
  # worker process.
  /var/lib/nanovm/snapshots/**        r,
  /var/lib/nanovm/fleet-snapshots/**  r,
  /var/lib/nanovm/runtime/**          r,

  # --- Per-VM runtime dir (vsock, UDS, scratch) -------------------------
  /var/run/nanovm/                    rw,
  /var/run/nanovm/**                  rwk,

  # --- /proc + /sys needed for KVM/cgroup introspection -----------------
  /proc/self/**                       r,
  /proc/sys/kernel/random/uuid        r,
  /sys/fs/cgroup/**                   r,
  /sys/devices/system/cpu/**          r,

  # --- Networking --------------------------------------------------------
  # `network vsock stream` requires AppArmor parser >= 3.0; see the
  # sibling control-plane profile for the version matrix.
  network inet  stream,
  network unix  stream,
  network vsock stream,

  # --- Capabilities ------------------------------------------------------
  # Do NOT deny sys_chroot here: the jailer legitimately calls
  # chroot(2) on the worker's rootfs before handing off. Add a scoped
  # allow + deny-afterwards only once the jailer gains a hook to drop
  # the capability post-chroot.
  deny capability sys_admin,
  deny capability sys_module,
  deny capability sys_rawio,
  deny capability sys_boot,
  deny capability sys_ptrace,
  deny capability mac_admin,
  deny capability mac_override,
  deny capability dac_override,

  # --- Mirror of the seccomp deny-list for a second line of defence ----
  deny mount,
  deny umount,
  deny pivot_root,
  deny ptrace,
}
