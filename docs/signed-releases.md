# Verifying signed releases and SBOMs

Starting with `v0.0.3`, every release artifact is auditable:

- **Release binaries** (`rust-nano-vm-<version>-<target>.tar.gz`) are
  built with [`cargo auditable`](https://github.com/rust-secure-code/cargo-auditable),
  which embeds a compressed dependency manifest inside each binary.
  Each tarball ships alongside a SHA256 checksum and an SPDX JSON SBOM
  (`*.spdx.json`) generated with [Syft](https://github.com/anchore/syft).
- **Container images** at `ghcr.io/ip888/nanovm-control-plane` and
  `ghcr.io/ip888/nanovm-control-plane-kvm` are signed with
  [Sigstore cosign](https://docs.sigstore.dev/) in keyless (OIDC) mode
  tied to this repository's GitHub Actions workflow, and carry an
  SPDX SBOM attached as a cosign attestation.

## Verifying a binary tarball

```sh
# Verify the checksum (portable shasum works on Linux + macOS).
shasum -a 256 -c rust-nano-vm-<version>-<target>.tar.gz.sha256

# Inspect the embedded dependency manifest.
cargo install cargo-audit --locked --features binary-scanning
cargo audit bin rust-nano-vm-<version>-<target>/nanovm-control-plane

# Or feed the binary to Syft directly.
syft rust-nano-vm-<version>-<target>/nanovm
```

## Verifying a container image signature

```sh
IMAGE=ghcr.io/ip888/nanovm-control-plane-kvm:<version>

cosign verify "${IMAGE}" \
  --certificate-identity-regexp '^https://github.com/ip888/rust-nano-vm/\.github/workflows/docker\.yml@refs/tags/v.*$' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

For pushes from `main` (the `edge` / `main` tags), replace the
`refs/tags/v.*` suffix with `refs/heads/main`.

## Verifying and extracting the image SBOM

```sh
cosign verify-attestation "${IMAGE}" \
  --type spdx \
  --certificate-identity-regexp '^https://github.com/ip888/rust-nano-vm/\.github/workflows/docker\.yml@.*$' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  | jq -r '.payload | @base64d | fromjson | .predicate' > sbom.spdx.json
```

The resulting `sbom.spdx.json` can be fed to Grype, Trivy, or any
other SPDX-aware scanner.

## Snapshot manifest signing

Release artefacts and container images are signed with keyless cosign
(§ above). **Snapshot backing files** — the per-tenant RAM images
nanovm restores to boot a VM — need a separate integrity check,
because they are produced at runtime from a customer's own payload
and cannot be signed with a GitHub OIDC-issued key. Threat-model
gap **G10** covers this case.

The snapshot crate ships an opt-in HMAC-SHA256 signing scheme. When
`NANOVM_SNAPSHOT_SIGNING_KEY` is set in the control-plane environment,
every call to `SnapshotStore::put` signs the manifest over the
canonical JSON plus the SHA-256 of the memory image, and every call
to `SnapshotStore::get` verifies both in constant time. A signed
snapshot cannot be swapped on disk; an unsigned snapshot cannot be
loaded under a deployment that has opted in (fail-closed).

### Generating a key

```sh
openssl rand -base64 48 > /etc/nanovm/snapshot-signing.key
chmod 0400 /etc/nanovm/snapshot-signing.key
```

48 random bytes → 64 characters of base64 → 48 bytes of key material.
The minimum accepted length is 32 bytes decoded; the snapshot crate
rejects shorter keys at startup.

### Wiring the key into the deployment

```sh
export NANOVM_SNAPSHOT_SIGNING_KEY="$(cat /etc/nanovm/snapshot-signing.key)"
nanovm-control-plane
```

On Kubernetes the Helm chart's `extraEnvFrom` is the cleanest path:
reference a Secret that every replica mounts. Every replica MUST see
the same key — a get on one replica against a put from another with
a mismatched key fails closed.

### Rotating the key

HMAC keys rotate by re-signing. Operationally:

1. Set `NANOVM_SNAPSHOT_SIGNING_KEY` to the new key on a single
   replica with write access to the snapshot store.
2. `GET` → `PUT` every snapshot id. Each round-trip verifies with
   the old key (fail-closed if the operator forgot to seed the
   old key first) and re-signs with the new key.
3. Roll every other replica onto the new key.

`SnapshotStore::put` is the only producer of signed manifests; the
control plane has no public endpoint that writes directly to the
backing file, so step 2 is sufficient.

### Backward and forward compatibility

* `memory_cow_sha256` and `signature` are `Option<...>` with serde
  `skip_serializing_if = "Option::is_none"`. A manifest written by
  an older version has neither field and parses unchanged.
* A deployment that has not opted in writes unsigned manifests and
  accepts both signed and unsigned.
* A deployment that opts in by setting the env var writes signed
  manifests on every `put`, and **refuses** to load an unsigned
  manifest from the store (`MissingSignature`).

### What the HMAC scheme does and does not protect

* Protects against a host-local attacker who can swap a backing
  file, modify a manifest field, or truncate the memory image on
  disk between put and get.
* Does **not** bind the signer's identity — every replica that
  holds the key can produce a valid signature. Treat the key like
  a service credential, not a developer signing identity.
* Does **not** replace the planned keyless-cosign attestation of
  release artefacts (above). That path covers "did Anthropic / the
  nanovm maintainers build this binary?"; this path covers "has
  this per-tenant runtime artefact been tampered with on disk?".

## Linux x86-64 KVM bundle

For archives produced by the updated release workflow, verify the outer
tarball checksum from a trusted source before extraction. Use an empty
directory. From inside the extracted Linux x86-64 directory, run:

```sh
sha256sum --check --strict SHA256SUMS
./nanovm --help
./nanovm-vmm-child --help
./nanovm-jailer --help
```

The inner manifest checks file integrity. It cannot authenticate an
untrusted archive. The release workflow generates its SPDX inventory
after adding the following files to the CLI and control plane:

- `nanovm-vmm-child` built with the production KVM and smoltcp features
- `nanovm-jailer` for launching the isolated worker
- `guest/nanovm-agent`, the static musl guest binary to include in the
  initramfs. Do not start it on the host.
- `tools/kernel/build-tiny-kernel.sh` and its configuration fragments

To build the JVM kernel locally, install the build dependencies listed in
the script, then run `KERNEL_PROFILE=jvm tools/kernel/build-tiny-kernel.sh`.
The builder verifies the Linux source tarball. The bundle excludes kernel
binaries, container layers, the JDK and application images. These have
separate provenance and licensing requirements. Older archives and other
architectures can contain only the control plane and CLI.
