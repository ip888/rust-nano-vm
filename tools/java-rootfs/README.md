# `tools/java-rootfs/`

Builds a Debian-slim–based rootfs containing:

- **Oracle JDK 21 LTS** (pinned point release), the JDK the target
  enterprise customer stack (Citibank et al.) standardises on.
- **Spring Petclinic** single-jar variant, built from a pinned commit
  of `spring-projects/spring-petclinic`.
- A minimal init (`/sbin/init` with a `/init` symlink) that configures
  the smoltcp link, launches the JVM, and starts the in-guest warmup
  and readiness HTTP services (`warmup.sh`).

Two build artifacts land in `cache/`, both from the exact same
staged filesystem:

| Artifact | Purpose | Booted by |
|---|---|---|
| **`initramfs.cpio.gz`** | RAM-backed rootfs the demo uses today | vm-kvm's existing `VmConfig.initrd` path |
| **`rootfs.ext4`** | Disk-backed rootfs for the eventual virtio-blk story | Not consumed by the current backend |

## Why initramfs, not virtio-blk (for the demo)

Two reasons:

1. **vm-kvm already loads initramfs.** `VmConfig.initrd` is fully
   plumbed — `load_initrd()` reads bytes into high guest RAM, boot
   params get `ramdisk_image` / `ramdisk_size` set. No new device
   code needed for the demo.
2. **MAP_PRIVATE fork of guest RAM captures the whole rootfs for free.**
   When the initramfs unpacks into a tmpfs at `/`, that tmpfs lives
   in guest memory. Our fork mechanism does copy-on-write on guest
   RAM pages — so each forked child inherits an identical, private
   rootfs at zero copy cost. That's the shape the sub-second
   fork-many demo wants.

Virtio-blk stays on the roadmap for a production-shape story (larger
disk-backed rootfs, arbitrary size, stateful workloads). It's a
substantial addition to `crates/vm-kvm` (~500-1000 LOC of virtio
state machine + MMIO trap handling) and doesn't unblock the demo.

## Why Debian, not Alpine

Oracle JDK 21 is glibc-linked. Alpine's musl userland breaks the JDK's
loader without a compatibility shim (`gcompat`), and shims are a known
source of subtle JVM misbehavior (JNI mismatches, hotspot crashes).
Debian 12 (bookworm) slim adds ~20 MiB over Alpine minirootfs but
avoids the whole class of issue.

## Sizes

- **`initramfs.cpio.gz`** — expected ~150 MiB compressed (JDK + jar
  are the bulk; cpio + gzip -9 give ~2:1 ratio on already-compressed
  content). Unpacks to ~450 MiB in guest RAM.
- **`rootfs.ext4`** — 450 MiB uncompressed (`ROOTFS_MB=450` default).
  Raise it if a future JDK point release outgrows the budget.

Because the initramfs unpacks to ~450 MiB in guest RAM, size guest
memory to at least **2 GiB** (`VmConfig.memory_mib = 2048`) — 450 MiB
for the unpacked rootfs + 1 GiB for the JVM heap + kernel + slack.

## Build

Host prerequisites (`build.sh` checks them upfront):

- `docker` with `buildx`
- `cpio`, `gzip`, `find` — the initramfs pack step needs these. GNU
  cpio (Linux) and BSD cpio (macOS default) are both fine; `build.sh`
  uses portable short-option calls.
- `sudo` + `mkfs.ext4` from `e2fsprogs` — **only if** you also pack
  the ext4 artifact. `SKIP_EXT4=1` skips it entirely.

The build tags the multi-stage image `linux/amd64` by default
(`TARGET_PLATFORM=linux/amd64` in `build.sh`). Oracle JDK 21 ships
x86-64 binaries; on Apple Silicon this pin makes Docker Desktop
select the amd64 base images and emulate the runtime under
Rosetta/QEMU, so `java -Xshare:dump` in the JDK-extract stage
succeeds instead of erroring with exec-format mismatch.

```sh
tools/java-rootfs/build.sh
# or, for rootless / CI (initramfs only, no ext4):
SKIP_EXT4=1 tools/java-rootfs/build.sh
# or, override the platform (e.g. arm64 for a native ARM64 JDK):
TARGET_PLATFORM=linux/arm64 tools/java-rootfs/build.sh
```

## Pins

| Component | Pinned to | Verified with |
|---|---|---|
| Oracle JDK | `21.0.5` (`jdk-21.0.5_linux-x64_bin.tar.gz`) | SHA-256 in `fetch.sh`; strict pinning is enforced by the demo |
| Petclinic builder | `eclipse-temurin:21-jdk@sha256:…` | Multi-platform image digest in `Dockerfile` |
| Spring Petclinic | commit specified in `Dockerfile` `ARG PETCLINIC_REF` | Git checkout by commit hash — no CDN in the loop |
| Debian base | `debian:12-slim@sha256:…` — `ARG DEBIAN_DIGEST` interpolated into both `FROM` lines | Digest — a bad pin fails the build at `docker buildx` time |

The `Dockerfile` accepts overrides via `--build-arg` so an operator on
a hardened image registry can substitute in-cluster mirrors.

## Selecting the Java restore gate through the control plane

For the Petclinic archive built here, use a version 2 operator registry
with `rootfs_kind` set to `initramfs+fork-hook`. Generate it from trusted,
immutable artifacts on the server. For example, from the repo root:

```sh
set -eu
registry=$(mktemp)
python3 - "$registry" <<'PY'
import hashlib, json, pathlib, sys
entry = dict(name="petclinic", visibility="public",
             rootfs_kind="initramfs+fork-hook",
             cmdline="console=ttyS0,115200 panic=1 rdinit=/init")
for key, path in [("kernel", "tools/kernel/cache/bzImage-jvm"),
                  ("rootfs", "tools/java-rootfs/cache/initramfs.cpio.gz")]:
    artifact = pathlib.Path(path).resolve(strict=True)
    entry[key] = str(artifact)
    with artifact.open("rb") as stream:
        entry[key + "_sha256"] = hashlib.file_digest(stream, "sha256").hexdigest()
pathlib.Path(sys.argv[1]).write_text(json.dumps(dict(version=2, templates=[entry])))
PY
export NANOVM_TEMPLATES_PATH="$registry"
```

Use Python 3.11+ and a private, authenticated test server with the KVM
fleet backend. Public visibility exposes this template to all authenticated
organizations on that server. Both image hashes are mandatory. Old readers
reject the unknown kind. A plain `initramfs` omits the acknowledgment gate.

Send this body to `POST /v1/vms` and start the returned VM with
`POST /v1/vms/{id}/start`:

```json
{"template":"petclinic","memory_mib":2048,"port_forwards":[{"guest_port":8080},{"guest_port":8081}]}
```

Wait for HTTP 200 at `/v1/vms/{id}/ports/8081/nanovm-ready` and
`/v1/vms/{id}/ports/8080` before taking a snapshot. On fork the VMM
requires the entropy seal and waits up to 60 seconds for a matching Java
acknowledgment. This does not establish application readiness. Repeat
both probes on each copy. Delete trial snapshots and VMs after testing.
