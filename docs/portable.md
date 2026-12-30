# Portable demo 0.1.0-rc1

Use a terminal on your desktop. No checkout, compiler, administrator access,
Docker or KVM is needed for the example. The executable uses NanoVM's Rust
Hypervisor interface with a mock backend. It snapshots configuration and
lifecycle state in memory and copies a sample counter separately for each
sequential worker. It cannot run your code. It provides no VM isolation,
boot measurements or portable guest snapshots.

## 1. Pick and verify a prerelease

Check System → About → System type on Windows or About This Mac on macOS.
M-series Macs use Apple Silicon. On Linux run `uname -m`. Use a matching
64-bit system. Linux requires glibc 2.34+ and libgcc. Open a new private download folder
and choose one file.

| Download | Verification | SHA-256 |
|---|---|---|
| [Linux x86-64](https://github.com/ip888/rust-nano-vm/releases/download/demo-v0.1.0-rc1/nanovm-demo-0.1.0-rc1-linux-x86_64.tar.gz) | [SHA-256](https://github.com/ip888/rust-nano-vm/releases/download/demo-v0.1.0-rc1/nanovm-demo-0.1.0-rc1-linux-x86_64.tar.gz.sha256) [SPDX](https://github.com/ip888/rust-nano-vm/releases/download/demo-v0.1.0-rc1/nanovm-demo-0.1.0-rc1-linux-x86_64.spdx.json) | `f00d2c91c30064c1640262e015698465654496095bb733519ebf5c79f9f0ffc0` |
| [Linux ARM64](https://github.com/ip888/rust-nano-vm/releases/download/demo-v0.1.0-rc1/nanovm-demo-0.1.0-rc1-linux-aarch64.tar.gz) | [SHA-256](https://github.com/ip888/rust-nano-vm/releases/download/demo-v0.1.0-rc1/nanovm-demo-0.1.0-rc1-linux-aarch64.tar.gz.sha256) [SPDX](https://github.com/ip888/rust-nano-vm/releases/download/demo-v0.1.0-rc1/nanovm-demo-0.1.0-rc1-linux-aarch64.spdx.json) | `be7894ae00fa1daf26a44fb13180fb1162ad517925202b24ad51d4618a306a48` |
| [macOS Apple Silicon](https://github.com/ip888/rust-nano-vm/releases/download/demo-v0.1.0-rc1/nanovm-demo-0.1.0-rc1-macos-aarch64.tar.gz) | [SHA-256](https://github.com/ip888/rust-nano-vm/releases/download/demo-v0.1.0-rc1/nanovm-demo-0.1.0-rc1-macos-aarch64.tar.gz.sha256) [SPDX](https://github.com/ip888/rust-nano-vm/releases/download/demo-v0.1.0-rc1/nanovm-demo-0.1.0-rc1-macos-aarch64.spdx.json) | `643aee30fe19406765d3eb3a4ad8d06bc7f21827376736269fa8673c8f0db32b` |
| [macOS Intel](https://github.com/ip888/rust-nano-vm/releases/download/demo-v0.1.0-rc1/nanovm-demo-0.1.0-rc1-macos-x86_64.tar.gz) | [SHA-256](https://github.com/ip888/rust-nano-vm/releases/download/demo-v0.1.0-rc1/nanovm-demo-0.1.0-rc1-macos-x86_64.tar.gz.sha256) [SPDX](https://github.com/ip888/rust-nano-vm/releases/download/demo-v0.1.0-rc1/nanovm-demo-0.1.0-rc1-macos-x86_64.spdx.json) | `11846e7dd4f6fe52c3f85963cc922996c23c716200f6923944c0773b9c7613ae` |
| [Windows x64](https://github.com/ip888/rust-nano-vm/releases/download/demo-v0.1.0-rc1/nanovm-demo-0.1.0-rc1-windows-x86_64.zip) | [SHA-256](https://github.com/ip888/rust-nano-vm/releases/download/demo-v0.1.0-rc1/nanovm-demo-0.1.0-rc1-windows-x86_64.zip.sha256) [SPDX](https://github.com/ip888/rust-nano-vm/releases/download/demo-v0.1.0-rc1/nanovm-demo-0.1.0-rc1-windows-x86_64.spdx.json) | `ed2b35900e14d2a2d3cf762720bb482669433f4b53876f41c272f409d95ae009` |
| [Windows ARM64](https://github.com/ip888/rust-nano-vm/releases/download/demo-v0.1.0-rc1/nanovm-demo-0.1.0-rc1-windows-aarch64.zip) | [SHA-256](https://github.com/ip888/rust-nano-vm/releases/download/demo-v0.1.0-rc1/nanovm-demo-0.1.0-rc1-windows-aarch64.zip.sha256) [SPDX](https://github.com/ip888/rust-nano-vm/releases/download/demo-v0.1.0-rc1/nanovm-demo-0.1.0-rc1-windows-aarch64.spdx.json) | `e1c43120da98426caac6095e931403b3c7220ee80315a7801862b82cc92ebe00` |

Before opening the archive, compare the entire digest with the table.
Use the command for your system in the folder containing just the archive.

| System | Check | Extract only on a match |
|---|---|---|
| Windows PowerShell | `(Get-FileHash -Algorithm SHA256 *.zip).Hash` | `Expand-Archive -LiteralPath (Get-Item *.zip).Name -DestinationPath . -ErrorAction Stop` |
| macOS | `shasum -a 256 *.tar.gz` | `tar -xzf *.tar.gz` |
| Linux | `sha256sum *.tar.gz` | `tar -xzf *.tar.gz` |

If your browser extracted the download automatically, save the original archive
to verify it before running anything. No Windows publisher signature or Apple
notarization is provided. Respect security prompts. If execution is blocked,
use the [benchmark results](https://nanovm.app/#results) or your approved Linux machine.

## 2. Run the included sample

Open the folder containing the executable in a terminal. On Windows,
look for `nanovm-demo.exe` inside the extracted folder and use PowerShell.

```powershell
.\nanovm-demo.exe doctor
.\nanovm-demo.exe run --workers 2
```

On Linux and macOS use

```sh
./nanovm-demo doctor
./nanovm-demo run --workers 2
```

Check the version and architecture. The backend should be `simulation`.
Expect two distinct fork IDs, each with fixture WarmSeed and counter 1.
The final event reports `"cleaned":true`. Exit code 0 means the run succeeded.

## 3. Reuse the snapshot or clean up

Run `./nanovm-demo session` or `.\nanovm-demo.exe session`. Enter these lines.

```text
prepare
snapshot
scale
scale --workers 2
status
stop
```

Status should show three forks, zero guests and one snapshot. Stop releases
it. Type `cancel` to abort with a nonzero status. The demo also clears state
at EOF. There is no server. Remove its extracted folder when done.

## Evidence and limits

[Native archive tests](https://github.com/ip888/rust-nano-vm/actions/runs/52848387001) ran each
[released package](https://github.com/ip888/rust-nano-vm/releases/tag/demo-v0.1.0-rc1)
in a fresh directory with a minimal environment. They checked architecture,
version, checksums, state reuse, errors, interruptions and leftover files.
A CI runner does not recreate every desktop's browser quarantine or software
policy. The demo's target-specific Cargo inventories cover normal and build
dependencies. See [source](https://github.com/ip888/rust-nano-vm/tree/demo-v0.1.0-rc1/crates/portable).

For a real guest, follow the [Linux KVM Quick Start](../README.md#quick-start-from-the-linux-download).
