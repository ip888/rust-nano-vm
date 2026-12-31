# `tools/python-rootfs/`

Builds a minimal **Python 3.12** sandbox rootfs for the `python-3-12`
template, shaped identically to `tools/node-rootfs/`.

Base: `python:3.12-alpine` (digest-pinned). pip is upgraded in the
build stage; packages the sandbox user installs at runtime (`pip
install …`) land in the ephemeral tmpfs overlay of the forked VM
and vanish on destroy, as the sandbox contract requires.

CI builds this image on every PR that touches
`tools/python-rootfs/**` or `crates/guest-agent/**` and runs the
same `python3 --version` smoke test in the container — see
`.github/workflows/sandbox-images.yml`.

## Template entry

```jsonc
{
  "name": "python-3-12",
  "description": "Python 3.12 (Alpine). 256 MiB.",
  "visibility": "public",
  "kernel": "/var/lib/nanovm/img/vmlinux",
  "rootfs": "/var/lib/nanovm/img/python-3-12-rootfs.ext4",
  "rootfs_sha256": "<cat cache/rootfs.sha256>",
  "cmdline": "console=ttyS0 reboot=k panic=1 pci=off",
  "default_memory_mib": 256,
  "labels": { "runtime": "python", "major": "3.12" }
}
```

See `tools/node-rootfs/README.md` for the full per-pin rotation
procedure and CI story.
