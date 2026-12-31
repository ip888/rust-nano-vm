# Linux x86-64 release readiness

The public download remains **v0.0.4-rc2**, a developer preview.
Source baseline for this checklist is
`17f53b953a145c551819a4f5f703df14b9a30020`.
A local candidate must stay private until separately approved.

## Verified on the Intel laptop

- A [fresh download](../README.md#quick-start-from-the-linux-download)
  passed the pinned SHA-256, strict file checks, doctor, BusyBox setup,
  Rust result and cleanup. The local client interrupt test left no KVM
  handle or new session directory.
- Checked 14 runtime and 24 portable assets against published sizes and
  digests, including SHA-256 sidecars and SPDX inventories. The seven
  website choices matched their published archive pins. All 18 archive
  and checksum URLs returned HTTP 200 on 31 December.
- Staged source CLI tests covered an independent Rust pair, static Go,
  dynamic Go and Rust, and both examples from digest-selected local OCI
  layouts. Invalid hashes, missing runtime files and insufficient budget
  stopped execution. These profiles have a [narrow contract](local.md#verify-an-application-in-a-source-candidate).
- Retain the [capture timings and limits](capture-2026-12-31/README.md)
  and [synthetic job measurements](execution.md) alongside a candidate.
  Compare like-for-like results when changing the worker or guest image.

## Before publishing a new archive

1. Pin the final reviewed tree and verify all required checks and security
   jobs against that revision. Record the exact kernel, configuration,
   matching source, compiler and guest dependency hashes. Keep the
   guest BusyBox setup separate from the shipped archive.
2. Reproduce the [release build steps](../.github/workflows/release.yml)
   locally for private testing. A matching tag push publishes assets.
   Reserve that action for an explicitly approved release.
   Check the embedded Rust dependency metadata and generate a fresh Syft
   SPDX inventory from the staged contents. Review the kernel, Python
   helpers, sample and external runtime libraries separately.
3. Verify both the archive digest against a trusted record and the inner
   SHA256SUMS in a clean private directory. Repeat setup, application
   checks, signal handling, pressure denial, guest isolation and teardown
   on the exact extracted candidate. Record every failure and retry.
4. Test clean Intel and AMD hosts and the supported distribution and
   kernel matrix. Keep the [Petclinic pressure gate](petclinic-pressure.md)
   open until a higher-headroom authorized host passes. The private console
   remains tied to its verified release manifest and sample.
5. Check every platform selection, link, digest and guide against the
   intended artifacts. Portable builds simulate execution. Windows and
   macOS local virtualization, two-host client qualification and native
   ARM64 KVM remain outside this evidence.
6. Document signing status before promotion. These downloadable archives
   have [checksums and SBOMs](signed-releases.md). No archive signature,
   Windows publisher identity or Apple notarization has been verified.
   Container signing is separate. Obtain explicit approval for a release
   and for any production site deployment.

For a reproducibility report include revision, architecture, kernel,
KVM access, available RAM and disk, stage, exit code and sanitized JSON
timings. Omit credentials, guest data, private paths and session tokens.
