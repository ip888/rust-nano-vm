# Quickstart

This walk-through builds the workspace, starts the control plane with
the in-process **mock** backend, and exercises the full
boot → snapshot → fork lifecycle with the `nanovm` CLI. The mock
backend needs no `/dev/kvm`, so this quickstart runs anywhere Rust
builds.

For the real KVM backend, see [KVM host setup](kvm-host.md) first.

## Prerequisites

- Rust toolchain matching [`rust-toolchain.toml`](https://github.com/ip888/Rust-nano-vm/blob/main/rust-toolchain.toml)
  in the repo (currently 1.100.1).
- Linux x86_64 host. macOS and Windows are not supported by the real
  backend; the mock backend runs on Linux only because other crates in
  the workspace depend on Linux APIs.
- `git` and `curl`.

## Build

```sh
git clone https://github.com/ip888/Rust-nano-vm.git
cd Rust-nano-vm
cargo build --release --workspace
```

The `kvm` feature stays opt-in. The default build uses the mock
backend; nothing in `cargo build --workspace` needs `/dev/kvm`.

## Start the control plane (mock backend)

```sh
NANOVM_CONTROL_PLANE_ADDR=127.0.0.1:8080 \
NANOVM_BACKEND=mock \
NANOVM_API_TOKENS=dev \
  ./target/release/nanovm-control-plane
```

The control plane is configured by environment variables. `mock` is
the default backend when `NANOVM_BACKEND` is unset; it simulates the
hypervisor in-process so you can run every CLI and HTTP flow without
KVM.

!!! warning "Tokens are required by default"
    The server refuses to start without `NANOVM_API_TOKENS`. For
    local dev you can set it to any value, or set
    `NANOVM_ALLOW_ANONYMOUS=1` to accept the risk explicitly — the
    latter should never be used on a reachable network, since every
    `/v1/*` route is then served to anonymous callers as
    `role=admin`.

Keep the server process running in a separate shell. The rest of the
quickstart assumes `NANOVM_TOKEN=dev` matches whatever you set on the
server.

```sh
export NANOVM_TOKEN=dev
```

## Create a sandbox and snapshot it

```sh
export NANOVM_SERVER=http://127.0.0.1:8080
./target/release/nanovm run --memory-mib 256 --vcpus 1
# Prints: vm-<id>

./target/release/nanovm ps
./target/release/nanovm snapshot vm-<id> --to /tmp/nvm-snap
# Prints: snap-<id>
```

## Fork the snapshot

```sh
./target/release/nanovm fork snap-<id> --count 3
# Prints three new vm-<id> lines.

./target/release/nanovm ps
```

Each `fork` creates a new VM from the snapshot without re-running the
cold boot. On the mock backend the fork completes synchronously; on
the real KVM backend forks are the milliseconds-level restore
measured in [Benchmarking](benchmarking.md).

## Clean up

```sh
./target/release/nanovm rm-vm vm-<id>
./target/release/nanovm rm-snap snap-<id>
```

## Where to go next

- [KVM host setup](kvm-host.md) — enable the real backend.
- [HTTP API](sdk/http-api.md) — drive the control plane from your own code.
- [Java SDK](sdk/java.md) — client, pinned to the same OpenAPI.
- [Testcontainers](sdk/testcontainers.md) — fork a warmed snapshot per
  `@SpringBootTest` class.
