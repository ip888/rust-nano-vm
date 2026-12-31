# Choose an execution host

Run the real sample on a trusted Linux x86-64 engine. Your terminal can be
on that host or on another computer. Keep the guest, kernel and snapshot on
the engine. A CPU architecture change requires a new workload build and
snapshot. An ARM64 CLI build alone cannot run this x86-64 guest.

| Where the engine would run | Current decision | What to check |
|---|---|---|
| Linux x86-64 | Local KVM path | Use the [verified release](local-intel.md) and doctor below. |
| Windows x64 with WSL 2 or a Linux VM | Conditional and unverified here | Run doctor inside Linux. Windows alone has no NanoVM KVM backend. |
| Intel Mac with an x86-64 Linux VM | Conditional and unverified here | Check KVM inside Linux. No native macOS backend. |
| Apple Silicon, Windows ARM64 or Linux ARM64 | Use a separate Linux x86-64 engine | An ARM Linux VM still needs an ARM backend and matching guest. |

## Check before running

Use the [Linux instructions](../README.md#quick-start-from-the-linux-download)
on the intended engine. In the extracted directory, before setup, run

```bash
uname -sm
test -r /dev/kvm && test -w /dev/kvm && ./nanovm local doctor
```

Require Linux x86_64 and a successful doctor result. Doctor opens the
device, checks [KVM API version 12](https://docs.kernel.org/virt/kvm/api.html)
and checks host resources. Then complete setup and run the bundled sample.
Only a successful guest run demonstrates execution. A Linux shell, Docker
or a device node alone is insufficient. If access fails, use an approved
Linux host. Do not change permissions, enable nesting or run as root.

[WSL settings](https://learn.microsoft.com/windows/wsl/wsl-config) describe
nested virtualization. [Hyper-V requirements](https://learn.microsoft.com/en-us/windows-server/virtualization/hyper-v/enable-nested-virtualization)
depend on host version, processor and VM configuration. Neither establishes
that a particular Linux kernel can expose working KVM.

[Apple Virtualization](https://developer.apple.com/documentation/virtualization/vzgenericplatformconfiguration/isnestedvirtualizationsupported)
provides a runtime nesting capability check on eligible M3 and later Macs.
That still gives an ARM host. [Hypervisor.framework](https://developer.apple.com/documentation/hypervisor)
would require a separate backend for vCPU state, interrupts, memory and
snapshots. The current engine uses Linux KVM.

## Connect to your own Linux engine

The optional [single-file client](../tools/demo/connect.py) needs Python
3.11+ and system OpenSSH for remote use. Save the trusted file as
`connect.py`. Use a previously verified Linux x86-64 release directory with
setup complete and GNU timeout at /usr/bin/timeout. Supply the absolute
path printed by Quick Start. Use a simple path without spaces or traversal.

For an authorized host with an existing, independently verified SSH host key
and noninteractive user access on port 22, substitute your own destination
and bundle path in both commands. On Windows use `py -3` in place of
`python3`.

```bash
python3 -ISB connect.py --ssh dev@lab.example --bundle /home/dev/nanovm doctor
python3 -ISB connect.py --ssh dev@lab.example --bundle /home/dev/nanovm run --workers 2
```

The client sends a fixed session plan over SSH to the bundled sample.
The engine's private control plane stays on Linux. There is no new listener,
token, uploaded binary or automatic fallback. The SSH client uses direct
connections with configuration files disabled, strict host key checking,
batch authentication, and no forwarding. If local policy requires a proxy
or managed SSH configuration, use your approved terminal on the host instead.
Do not bypass a host verification prompt or enter a secret on the command line.

To exercise the same contract directly on the Linux engine use
`--local` instead of `--ssh dev@lab.example`. Confirm the execution label,
distinct fork IDs, a WarmSeed counter of one for each worker and final
cleanup. These checks validate the response from a trusted engine. They do
not attest remote hardware. Linux applies a 120-second timeout with a
15-second termination grace period. After a disconnect or timeout check
the engine for surviving guests and private session directories before
retrying. Remote SSH execution still requires an independent two-host trial.

### Select a sample workload

Use `--preset rust-smoke` for one worker or `--preset rust-pair` for two
in the same batch. Choose either a preset or `--workers`. The existing
default remains one worker. On the engine host, run the local checks first.

```sh
bundle=/absolute/path/printed/by/quick-start
python3 -ISB connect.py --local --bundle "$bundle" doctor
python3 -ISB connect.py --local --bundle "$bundle" run --preset rust-pair
```

Doctor checks one worker and reports the CPU count. It cannot reserve future
capacity. Run checks the requested width on the engine. The JSON events
include parent and snapshot times, per-fork milestones in microseconds,
verified counters and inventory before stop. Check the final cleanup flag.
On transport failure inspect the engine before retrying. Same-host evidence
alone cannot qualify remote operation. Two-host validation remains pending.
