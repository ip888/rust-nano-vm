# `tools/kvm-images/`

The fetch script verifies two Firecracker sample artifacts by SHA-256.
`Dockerfile.kvm` includes them for compatibility. The sample `vmlinux`
is ELF. NanoVM's KVM loader requires a bzImage, so this pair cannot
serve as a KVM boot test. For a working guest start with the
[Python or Node.js catalogue](../demo/README.md).

## What it downloads

| File | Source | Size | Purpose |
| --- | --- | --- | --- |
| `vmlinux` | Firecracker `hello-vmlinux.bin` | ~20 MiB | ELF kernel fixture |
| `rootfs.ext4` | Firecracker `hello-rootfs.ext4` | 30 MiB | Alpine Linux userspace |

See [fetch.sh](fetch.sh) for the source URLs and exact SHA-256 digests.

## Usage

```sh
./fetch.sh /some/target/dir
```

Writes `/some/target/dir/{vmlinux,rootfs.ext4}`. Fails loudly on a
network error or SHA-256 mismatch: `KERNEL_SHA`/`ROOTFS_SHA` are pinned
(see "Refreshing the pins" below).

`Dockerfile.kvm` runs it during the builder stage; nothing needs to
be done on the host manually.

## Refreshing the pins

A changed download fails verification. Check the source and review the
replacement independently before updating the pins. Update the digests in
`fetch.sh` and [the sample registry](../../deploy/templates/templates.sample.json)
together, increment `SCHEMA_VERSION` and rerun the fetch into an empty
directory. Check the kernel format with `file` before using new artifacts.

## Using these images with the template registry

The container stores these files in `/usr/local/share/nanovm/`. The
sample registry uses `/var/lib/nanovm/img/` instead. When checking
registry loading, set the paths to the actual locations in your
environment. A successful mock lifecycle checks the API only.
See [`docs/templates.md`](../../docs/templates.md).
