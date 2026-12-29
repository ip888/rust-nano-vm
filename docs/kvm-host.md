# KVM host setup

The real (non-mock) backend requires a host with `/dev/kvm` accessible.
This document lists the cheapest viable options.

## Quick check

Run the local diagnostic on the Linux x86-64 machine that will host the
VM. Use the intended memory size and an existing snapshot directory.

```sh
cargo run --locked -p cli --bin nanovm -- doctor --memory-mib 384 --snapshot-dir /var/tmp
```

The command opens the KVM device and checks its API version. It checks
host available memory and writable filesystem capacity for one guest
and one full snapshot, with a 768 MiB reserve in each check. Choose a
disk-backed directory. The check rejects tmpfs and ramfs and checks for
at least six free inodes when the filesystem reports an inode limit.
Additional devices can require more files. It exits
with status 1 on a failed check. A world-writable KVM device produces
a warning. It never contacts the server, changes permissions or boots
a VM.

Run the command in the same cgroup as the intended worker. For each
visible cgroup v2 level with a finite `memory.max`, the diagnostic
subtracts that level's `memory.current`. The tightest remaining budget
must also fit the guest and reserve. This conservative estimate counts
reclaimable cache as used. It can change as sibling processes allocate
memory. An unavailable controller, a hidden path or unreadable counters
produce a warning. Readable limits still apply when other counters are
missing. If usage is missing or invalid, the finite maximum still bounds
available memory. A known insufficient bound fails the check. A larger
bound with incomplete counters produces a warning and cannot confirm
sufficient headroom. The check reports unknown headroom if the cgroup v2 mount at
`/sys/fs/cgroup` cannot be mapped to the caller's namespace root. Check any limits outside the visible hierarchy, the
worker's own configuration, memory pressure and space for additional
copies separately. The Java trial has its own running resource guards.

To inspect the device and CPU flags manually:

```sh
ls -la /dev/kvm                 # device should exist, mode 0660, owned root:kvm
grep -E 'vmx|svm' /proc/cpuinfo # at least one CPU flag must appear
kvm-ok                          # Ubuntu convenience check; exits 0 if usable
```

If the device is missing, check firmware virtualization settings, kernel
module availability and whether the host exposes the device to your
container or nested VM.

## Continue developing without `/dev/kvm` (safe scope)

You can still make high-value progress before you have a KVM-capable host:

- Advance unit-testable crates and wire formats (`virtio-queue`,
  `virtio-vsock`, `virtio-fs`, `snapshot`, `proto`).
- Improve `vm-mock`-backed control-plane and CLI behavior.
- Keep non-KVM CI quality green:
  - `cargo build --workspace`
  - `cargo test --workspace`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo fmt --all -- --check`
- Keep KVM-specific work behind feature flags/abstractions, validating
  logic with `vm-mock` and unit tests until host bring-up time.

## When `/dev/kvm` becomes mandatory

You must switch to a KVM-capable host once you need to implement or
verify:

- opening `/dev/kvm`
- a real VM/vCPU run loop
- UART serial output path (`ttyS0`, "hello from guest")
- end-to-end `nanovm exec` over real `virtio-vsock` + `/dev/vsock`

### Practical “you now need KVM” signals

- You are blocked on behavior that only appears in real vCPU execution or
  device emulation timing.
- You need `nanovm run ...` to produce actual guest boot serial output.
- You need to validate guest-agent communication over real vsock, not
  stdin/stdout scaffolding.
- You need realistic performance numbers (especially snapshot/fork
  benchmarking).

## Option 1 — Local Linux (free, fastest iteration)

Any modern Intel/AMD laptop or desktop with virtualisation enabled:

```sh
sudo apt install qemu-kvm libvirt-daemon-system
sudo usermod -aG kvm $USER       # log out / back in
ls /dev/kvm                      # should now be accessible without sudo
```

macOS and Windows developers: run Linux in a VM that supports nested virt
(Parallels on Apple Silicon does not expose VT-x; VMware Fusion / UTM on
M-series cannot run KVM). Realistically, use cloud for development if you
aren't on Linux.

## Option 2 — GCP with nested virtualisation (~$0.10/hr)

```sh
gcloud compute instances create rnvmdev \
  --zone=us-central1-a \
  --machine-type=n2-standard-4 \
  --image-family=ubuntu-2204-lts --image-project=ubuntu-os-cloud \
  --enable-nested-virtualization \
  --min-cpu-platform="Intel Cascade Lake"
```

Caveats: nested virt has a non-trivial perf tax (~20–40% vs bare metal).
Fine for development; use Option 3 for benchmarks.

New-account credit ($300) covers many weeks of an n2-standard-4.

## Option 3 — AWS bare metal (~$0.30–0.50/hr)

```sh
aws ec2 run-instances \
  --image-id ami-0c7217cdde317cfec \
  --instance-type c5n.metal \
  --key-name rnvm-bench
```

Real KVM performance, no nested-virt tax. Use for weekly benchmark runs
and reproducing the headline cold-start numbers.

`m5.metal` and `c7i.metal-*` are also good; pick whichever region is
cheapest on-demand the week you need it.

## Option 4 — Hetzner dedicated (~€40/month)

Cheapest continuous bare-metal host. `AX41-NVMe` or similar. Good for a
dedicated CI runner once KVM-backed benchmarks become part of merge gating.

## Option 5 — Free tier / credits stacking

- GCP $300 new-account credit → 2–3 months of an n2-standard-4.
- Oracle Cloud Always Free: A1 (Ampere) instances expose `/dev/kvm`.
- AWS educate (if eligible).

## Recommendation

- **Development**: local Linux if available, else GCP nested virt.
- **Benchmarks**: AWS c5n.metal on demand, run weekly.
- **CI**: Ubuntu runners (no KVM) for trait/mock tests; a self-hosted
  Hetzner or AWS instance for KVM-gated integration tests.

## Once you have a host

```sh
git clone https://github.com/ip888/Rust-nano-vm.git
cd Rust-nano-vm
cargo build -p vm-kvm --features kvm
cargo test -p vm-kvm --features kvm
cargo clippy --workspace --all-targets --features vm-kvm/kvm -- -D warnings
```
