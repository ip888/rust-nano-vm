# `tools/chrome-rootfs/`

Builds a minimal **headless Chromium** sandbox rootfs for the
`headless-chrome` template. Debian slim–based because the Alpine
chromium package ships without the sandbox / fonts stack most
browser-agent workflows need.

## Why `--no-sandbox` in the smoke test

Chromium's own user-namespace sandbox refuses to run as PID 1 (the
rootfs ships as a bare rootfs, not a Linux distro with `root`). In
the microVM the kernel namespace already isolates the guest, so
running Chromium without its userland sandbox is fine. The
production template cmdline adds `--no-sandbox` to the agent's
default exec so agents can call it directly.

## Image size

The Debian + Chromium layers come to ~450 MiB — larger than the
Alpine images but still an order of magnitude smaller than a
generic playwright-in-a-VM baseline. Kept trim via
`--no-install-recommends` and no fonts beyond `fonts-liberation`.

## Template entry

```jsonc
{
  "name": "headless-chrome",
  "description": "Headless Chromium on Debian 12 slim. 768 MiB.",
  "visibility": "public",
  "kernel": "/var/lib/nanovm/img/vmlinux",
  "rootfs": "/var/lib/nanovm/img/headless-chrome-rootfs.ext4",
  "rootfs_sha256": "<cat cache/rootfs.sha256>",
  "cmdline": "console=ttyS0 reboot=k panic=1 pci=off",
  "default_memory_mib": 768,
  "labels": { "runtime": "chromium", "variant": "headless" }
}
```

See `tools/node-rootfs/README.md` for the full per-pin rotation
procedure and the two-stage build flow.
