# `tools/node-rootfs/`

Builds a minimal **Node.js 20** sandbox rootfs for the `node-20`
template. Alpine-based so the image stays under 200 MiB; the Rust
guest-agent is baked in as `/usr/sbin/nanovm-agent` and `/sbin/init`
mounts the pseudo-filesystems and execs it.

## Pipeline

1. `build.sh`
2. Stage 1 of the Dockerfile builds `crates/guest-agent` as a static
   `x86_64-unknown-linux-musl` binary with `-C relocation-model=static`
   so it's `ET_EXEC`, not `ET_DYN` (the tinyconfig kernel can't exec
   a static-PIE).
3. Stage 2 lays Node 20 on `node:20-alpine` (pinned by digest),
   copies the agent and `init.sh`.
4. `build.sh` smoke-tests `node --version` and exports the rootfs
   tarball to `cache/image.tar`. If run as root with `SKIP_EXT4` unset,
   it also packs `cache/rootfs.ext4` for KVM boot.

## CI

`.github/workflows/sandbox-images.yml` builds this image on every PR
that touches `tools/node-rootfs/**` or `crates/guest-agent/**` and
runs the same smoke test in the container. The rootfs.ext4 pack
uses `mkfs.ext4 -d` to fill the image from the exported docker
tarball without a loopback mount, so CI produces the finished
rootfs.ext4 as a workflow artefact (14-day retention) — the laptop
and the production server only download and verify it.

## Pins

| Thing | Default | ARG |
| --- | --- | --- |
| Rust Alpine (agent build) | `rust:1.82-alpine` | `RUST_ALPINE` |
| Node Alpine (rootfs base) | `node:20-alpine` | `NODE_ALPINE` |

Tighten by appending `@sha256:<digest>` to the default once the
first CI build has produced a known-good reference — e.g.:

```sh
docker buildx build \
  --build-arg NODE_ALPINE=node:20-alpine@sha256:<digest> \
  ...
```

and then update the `ARG` default in `Dockerfile` to match.

## Template entry

Once built and placed at `/var/lib/nanovm/img/node-20-{vmlinux,rootfs.ext4}`,
add this to `templates.json`:

```jsonc
{
  "name": "node-20",
  "description": "Node.js 20 (Alpine). 256 MiB.",
  "visibility": "public",
  "kernel": "/var/lib/nanovm/img/vmlinux",
  "rootfs": "/var/lib/nanovm/img/node-20-rootfs.ext4",
  "rootfs_sha256": "<cat cache/rootfs.sha256>",
  "cmdline": "console=ttyS0 reboot=k panic=1 pci=off",
  "default_memory_mib": 256,
  "labels": { "runtime": "node", "major": "20" }
}
```
