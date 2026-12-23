# `nanovm` CLI

`nanovm` is a thin REST client over the control plane. Every subcommand
maps to one or more `/v1/*` routes; running the CLI against the mock
backend is the fastest way to exercise the full lifecycle.

## Global flags

- `-v, --verbose` — repeat for more detail (`-vv`, `-vvv`).
- `--server <URL>` — base URL of the `nanovm-control-plane` server.
  Defaults to `http://127.0.0.1:8080`, overridable with
  `$NANOVM_SERVER`.
- `--token <TOKEN>` — bearer token presented to `/v1/*`. Required when
  the server has `NANOVM_API_TOKENS` set. Also read from
  `$NANOVM_TOKEN`.

## Lifecycle

| Command | What it does |
|---|---|
| `nanovm run [image] [--snapshot-dir DIR] [--memory-mib N] [--vcpus N] [--no-start]` | Boot a VM from an image, or restore from a snapshot directory. Prints `vm-<id>`. |
| `nanovm ps` | List known VMs. |
| `nanovm inspect vm-<id>` | `GET /v1/vms/:id`. |
| `nanovm start vm-<id>` | `POST /v1/vms/:id/start`. |
| `nanovm stop vm-<id>` | `POST /v1/vms/:id/stop`. |
| `nanovm rm-vm vm-<id>` | Destroy the VM. |

## Guest interaction

| Command | What it does |
|---|---|
| `nanovm exec vm-<id> -- cmd…` | Run a command inside the guest. |
| `nanovm cp <src> <dst>` | Copy files between the host and a guest path (`vm-<id>:/path`). |

## Snapshots and forks

| Command | What it does |
|---|---|
| `nanovm snapshot vm-<id> --to DIR` | Take a snapshot and persist it to `DIR` as a `snapshot::Manifest`. Prints `snap-<id>`. |
| `nanovm snapshots` | List known snapshots. |
| `nanovm fork snap-<id> --count N` | Fork N new VMs from a snapshot. |
| `nanovm rm-snap snap-<id>` | Delete a snapshot from the control plane. |

Ids are accepted either as the raw `u64` or the display form
(`vm-<id>` / `snap-<id>`). The directory produced by `snapshot --to` is
the input for `nanovm run --snapshot-dir`.
