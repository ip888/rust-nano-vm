# Sandbox templates

A **template** is a named, immutable pointer to a bootable image set
— `(kernel, rootfs, cmdline, defaults)` plus optional labels and an
optional warm base snapshot id — with public-or-org tenancy.
Customers launch sandboxes by name (`POST /v1/vms {"template":
"python-3-12-slim"}`) instead of handing over `kernel` / `rootfs`
paths themselves.

## Enabling the registry

The control plane loads the registry at startup from a JSON file:

```sh
export NANOVM_TEMPLATES_PATH=/etc/nanovm/templates.json
# Optional: require every entry to carry declared SHA-256 hashes
# and verify them on load.
export NANOVM_TEMPLATE_IMAGE_VERIFY=1
```

A missing or empty `NANOVM_TEMPLATES_PATH` disables the feature:
`GET /v1/templates` returns an empty list and
`CreateVmRequest.template` resolves to `404` for every name. The
legacy `kernel` / `rootfs` fields on `CreateVmRequest` keep working
either way.

If the registry file is present but malformed (bad JSON, unknown
`version`, duplicate names, invalid visibility, declared hash
mismatch under `NANOVM_TEMPLATE_IMAGE_VERIFY=1`), the server **refuses
to start**. The error is logged with the offending template name.

## File format

Replace the abbreviated hashes below with the SHA-256 digests of your actual files.
Template names allow lowercase ASCII letters, digits and hyphens.

```jsonc
{
  "version": 1,
  "templates": [
    {
      "name": "python-3-12-slim",
      "description": "Python 3.12 + uv + pip. 512 MiB.",
      "visibility": "public",
      "kernel": "/var/lib/nanovm/img/vmlinux",
      "kernel_sha256": "882fa4…cef",
      "rootfs": "/var/lib/nanovm/img/python-3.12-slim.ext4",
      "rootfs_sha256": "7a1c…",
      "cmdline": "console=ttyS0 reboot=k panic=1 pci=off",
      "default_vcpus": 1,
      "default_memory_mib": 512,
      "labels": { "runtime": "python", "major": "3.12" }
    }
  ]
}
```

Field reference:

| Field | Required | Notes |
| --- | --- | --- |
| `name` | yes | `[a-z0-9][a-z0-9-]{0,62}`. Immutable; a new version is a new name (`python-3-12`, `python-3-13`). |
| `description` | no | One-line string surfaced on `GET /v1/templates`. |
| `visibility` | yes | `"public"` or `"org"`. |
| `owner_org` | if `visibility == "org"` | Org id this template is scoped to. Forbidden when `visibility == "public"`. |
| `kernel` | yes | Absolute on-host path to the kernel image. |
| `kernel_sha256` | no (yes when `NANOVM_TEMPLATE_IMAGE_VERIFY=1`) | Lowercase hex SHA-256 of the kernel file. Verified on load. |
| `rootfs` | yes | Absolute on-host path to the rootfs image. |
| `rootfs_sha256` | no (yes under strict mode) | Lowercase hex SHA-256 of the rootfs file. |
| `cmdline` | no | Kernel command line. Empty is allowed but unusual. |
| `default_vcpus` | no | Surfaced by `GET /v1/templates`. Advisory in phase 1 — the request's `vcpus` wins. |
| `default_memory_mib` | no | Same policy as `default_vcpus`. |
| `base_snapshot_id` | no | Reserved metadata. Creating a VM by template name currently performs a cold boot. |
| `labels` | no | Free-form `{string → string}` map surfaced to callers. |

## Initramfs templates

Registry version 1 retains its block-device behavior. Version 2 also
accepts `"rootfs_kind": "initramfs"` and `"initramfs+fork-hook"`. Use the
latter only for guests that acknowledge each fork after reseeding. The
default is `"block"`. Older
servers reject version 2. The registry file loader requires both image
hashes for an initramfs, even when verification is optional for disks.
Protect the local files from changes after startup.

With an initramfs template, `rootfs` names the archive to load into memory.
The server skips the default disk, uses the template kernel and command
line (default `rdinit=/init`), and supplies a vsock CID if omitted. The
request must omit `kernel`, `rootfs`, `snapshot_dir` and nonempty `cmdline`.
The kernel entropy seal stays enabled. See the [Python catalogue](../tools/demo/README.md)
for the guest clock handshake and an authenticated two-copy example.

## Tenancy and discovery

The [OpenAPI document](openapi.json) describes both discovery endpoints.
With authentication enabled, viewers, developers and administrators can call
`GET /v1/templates` to list public templates and templates owned by their
organization. `GET /v1/templates/{name}` returns 404 for unknown names and
templates owned by another organization.

Creating a VM requires a developer or administrator. A viewer receives 403
before the server resolves the template. An authorized creator receives 404
for unknown or invisible names. Specify `vcpus` and `memory_mib` in the
request to use the sizes advertised by the template.

## Block template resolution order on `POST /v1/vms`

The override order below applies to block templates. For both initramfs
kinds, omit `kernel`, `rootfs`, `cmdline` and `snapshot_dir` in the request.
The server rejects those overrides with HTTP 400.

```
1. request.kernel / request.rootfs    (set → wins; "explicit override")
2. request.template                   (resolve → fill kernel / rootfs / cmdline)
3. NANOVM_DEFAULT_KERNEL_PATH / …     (fall-through for anything still unset)
```

A power user who normally runs `template: "python-3-12-slim"` can
still point at a staging rootfs for a one-off boot:

```jsonc
{ "template": "python-3-12-slim", "rootfs": "/mnt/staging/custom.ext4" }
```

The explicit `rootfs` wins; `kernel` and `cmdline` still come from the
template.

## Sample

`deploy/templates/templates.sample.json` ships one entry,
`alpine-base`, pointing at the Firecracker "hello" kernel + rootfs
that `tools/kvm-images/fetch.sh` lays down. Copy the file somewhere,
point `NANOVM_TEMPLATES_PATH` at it, restart the control plane, and
use `POST /v1/vms {"template":"alpine-base"}` to create the VM. Start it
with `POST /v1/vms/{id}/start` and release it with `DELETE /v1/vms/{id}`.

## Adding your own template

1. Build or fetch a kernel + rootfs pair. The in-tree shape is a
   Docker multi-stage build whose filesystem is exported, packed with
   `mksquashfs` or `genext2fs`, and checked with SHA-256 — see
   `tools/java-rootfs/` for a worked example, or
   `tools/kvm-images/fetch.sh` for a minimal download + pin.
2. Copy the two files to the on-host path the control plane runs
   under (typically `/var/lib/nanovm/img/`).
3. Compute their SHA-256:

   ```sh
   sha256sum /var/lib/nanovm/img/vmlinux /var/lib/nanovm/img/python-3.12-slim.ext4
   ```

4. Add an entry to `templates.json` with the name, visibility, paths,
   cmdline, and hashes. Keep the file sorted by name for readability.
5. Restart the control plane. The startup log line
   `loaded sandbox template registry count=<N>` confirms the number
   of entries picked up.

## CLI

The `nanovm` CLI has `templates` subcommands against the same HTTP
API an SDK would use:

```sh
# List the templates the caller can see (public + their own org).
nanovm templates list
NAME                     VIS      VCPU     MEM   DESCRIPTION
alpine-base              public      1  128 MiB  Minimal Alpine userspace…

# Show paths and boot settings. Digests remain in the local registry.
nanovm templates show alpine-base

# Use a template name in place of an image path.
nanovm run --template alpine-base --memory-mib 128

# For a registered web service, expose its guest ports on server loopback.
nanovm run --template web --port 8080 --port 8081 --memory-mib 512
```

These commands use `NANOVM_SERVER` and `NANOVM_TOKEN`. Each `--port`
requests an ephemeral listener on the server's loopback interface.
Use the authenticated `/v1/vms/{id}/ports/{guest_port}` route to reach
the service. A running VM can still be waiting for the service to start.
Specify memory and CPU counts appropriate for the guest. The CLI defaults
to 256 MiB and one vCPU.

## Select a registered OCI image

Upgrade the control plane first. Its registry loader must accept version 2
and `GET /v1/templates` must include `rootfs_kind` and `labels` for each
visible image. A version 1 server cannot resolve this command. Starting
from the example above, set the top-level `version` to `2`, point `rootfs`
at the guest archive and set `rootfs_kind` to `initramfs`. Supply both
`kernel_sha256` and `rootfs_sha256`. For guests requiring a fork
acknowledgment, use a server with support for `initramfs+fork-hook`
and select that kind. Set the kernel command line for the actual guest.
For the [reference catalogues](../tools/demo/README.md), use the matching
kernel profile and archive, set `cmdline` to
`console=ttyS0,115200 panic=1 rdinit=/init` and restart the control
plane with the same trusted configuration on each replica.

Both archive modes always require and verify both hashes. The optional
`NANOVM_TEMPLATE_IMAGE_VERIFY=1` applies to **every** entry. Before enabling
it, supply both hashes for all existing block templates as well. A missing
hash on any entry under this policy prevents server startup.

The catalogue build prints a local Docker image ID. That value alone
does not establish a repository manifest digest. Use `--image` only when
you have recorded the exact repository manifest used for the archive. For a
local-only build without a manifest digest, register the verified archive
and use `--template` as shown in the readiness example below.

An operator can label an existing, verified version 2 initramfs template
with the exact OCI reference used to build its guest. For example, add
this field to the template, substituting the manifest digest you recorded
during import.

```json
{"labels": {"oci.image": "registry.example.org/team/catalogue@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}
```

Use the same reference when starting the service.

```sh
nanovm run --image registry.example.org/team/catalogue@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa \
  --memory-mib 384 --port 8080
```

The example assumes a registered Python catalogue with port 8080.
A successful start reports VM launch only. Immediately perform the
[guest readiness check](#check-readiness-and-inspect-a-reference-guest)
using the returned VM ID. For the trusted catalogue, the initial clock
must be set within 45 seconds. Other workloads need their own readiness
probe and may have different memory requirements.

The CLI lists visible templates, requires exactly one matching label and
sends that template name to the normal VM creation endpoint. Supported
boot modes are `initramfs` and `initramfs+fork-hook`. Missing or duplicate
matches, legacy entries and tag-only references fail before VM creation.

This is a registry lookup. There is no image pull or automatic conversion.
The operator vouches for the association between the OCI manifest and
the guest archive. The server verifies the kernel and archive hashes
when loading the registry. KVM reopens both paths during VM creation,
even with `--no-start`. Missing or unreadable files can fail creation.
KVM does not repeat the registry hash check when opening those files.
Protect the files and their parent directories against writes. Publish each update at new,
immutable kernel and archive paths with a new template name. Keep the
mapping consistent across replicas since lookup and launch are separate
requests. Use `--template` to select a
specific registered variant when several share an image.

## Reloading

Phase 1 has no live-reload endpoint; a `SIGHUP`-driven reload is on
the roadmap. For now, restart the control plane. On Kubernetes the
Helm chart's existing rolling update is sufficient — callers hit the
old pod until the new one is ready.

## Check readiness and inspect a reference guest

Use the ID printed by `nanovm run`. For example, if the server has the
trusted Python catalogue registered as `python` and returns VM 1:

```sh
nanovm run --template python --memory-mib 384 --port 8080
nanovm wait 1 --port 8080 --catalogue-clock --timeout-secs 45
nanovm logs 1 --lines 20
```

The catalogue waits up to 45 seconds for its initial time. Start the wait
immediately after launch. The opt-in flag runs the reference guest's
`/nanovm/clock` through authenticated guest exec and checks its response
against the CLI host clock. Use a time-synchronized client and a trusted
guest. Repeat after restore before using the service. This cannot correct
the clock before the first restored instruction.

Without this flag the check only issues HTTP GETs to the forwarded port.
Each request may change application state, including a request counter.
For a Petclinic VM with both ports forwarded, use its own warmup marker:

```sh
nanovm wait 1 --port 8081 --path /nanovm-ready --timeout-secs 240
nanovm wait 1 --port 8080
nanovm logs 1 --source petclinic
```

The check retries HTTP 404 and server errors until the deadline. Only
HTTP 200 succeeds. Redirects are never followed. Validate response content
separately. Logs read the catalogue's `/run/nanovm/app.log` or Petclinic's
`/tmp/petclinic.log` via the guest file API. The client limits the encoded
response to 4 MiB and prints the last 40 lines by default. Treat logs as
private application data.
