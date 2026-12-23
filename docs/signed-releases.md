# Verifying signed releases and SBOMs

Starting with `v0.0.3`, every release artifact is auditable:

- **Release binaries** (`rust-nano-vm-<version>-<target>.tar.gz`) are
  built with [`cargo auditable`](https://github.com/rust-secure-code/cargo-auditable),
  which embeds a compressed dependency manifest inside each binary.
  Each tarball ships alongside a SHA256 checksum and an SPDX JSON SBOM
  (`*.spdx.json`) generated with [Syft](https://github.com/anchore/syft).
- **Container images** at `ghcr.io/ip888/nanovm-control-plane`,
  `ghcr.io/ip888/nanovm-control-plane-kvm`, and
  `ghcr.io/ip888/nanovm-operator` are signed with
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
  --certificate-identity-regexp '^https://github.com/ip888/Rust-nano-vm/\.github/workflows/docker\.yml@refs/tags/v.*$' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

For pushes from `main` (the `edge` / `main` tags), replace the
`refs/tags/v.*` suffix with `refs/heads/main`.

## Verifying and extracting the image SBOM

```sh
cosign verify-attestation "${IMAGE}" \
  --type spdx \
  --certificate-identity-regexp '^https://github.com/ip888/Rust-nano-vm/\.github/workflows/docker\.yml@.*$' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  | jq -r '.payload | @base64d | fromjson | .predicate' > sbom.spdx.json
```

The resulting `sbom.spdx.json` can be fed to Grype, Trivy, or any
other SPDX-aware scanner.
