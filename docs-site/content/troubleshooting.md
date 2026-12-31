# Troubleshooting

## `/dev/kvm` missing on a Linux host

Check CPU flags first. If `vmx` or `svm` appears in `/proc/cpuinfo`
but `/dev/kvm` does not exist, enable Intel VT-x or AMD-V in the host
firmware and reboot. If neither flag appears, the host is not usable
as a KVM backend — develop on the mock backend instead. See
[KVM host setup](kvm-host.md).

## Resource lookup returns HTTP 404

A `not_found` response can indicate an inaccessible or missing resource.
Check the selected organization and the resource ID. Older releases may
return `unknown_vm`, `unknown_snapshot` or an ownership-related 403.

The control-plane ids are scoped to the live server. A restart of the
control plane without a persisted state store loses the in-memory
registry. Either rerun the lifecycle, or enable persistence so VM and
snapshot ids survive restarts.

See [`docs/restart-recovery.md`](https://github.com/ip888/Rust-nano-vm/blob/main/docs/restart-recovery.md).

## Control plane refuses to start: `NANOVM_API_TOKENS is empty`

Since PR #351 the server refuses to start without tokens unless
`NANOVM_ALLOW_ANONYMOUS=1` is set explicitly. Set
`NANOVM_API_TOKENS` to a comma-separated list of bearer tokens for
production; use `NANOVM_ALLOW_ANONYMOUS=1` only for local dev and
the embedded test harness.

## `401 Unauthorized` on `/v1/*`

The server has `NANOVM_API_TOKENS` set and the request is missing
or has the wrong token. Pass a matching bearer token with `--token`
on the CLI, `$NANOVM_TOKEN`, the SDK's `apiToken(...)`, or the
Testcontainers builder. The token is sent only to the configured
base URL.

## `cargo build` fails on a non-Linux host

The workspace targets Linux. On macOS and Windows, build inside a
Linux VM or container. The default build does not require
`/dev/kvm`; the `kvm` feature stays opt-in so hosted CI runs green.

## Tests under `crates/vm-kvm/tests/*_boot.rs` are skipped

That is intentional — those integration tests follow a
skip-when-fixtures-missing pattern so the workspace stays portable
without `/dev/kvm`. On a KVM-capable host, place the kernel and
rootfs fixtures where the test setup expects them.

## Fork from a cold snapshot is slower than the benchmarks suggest

The published fork latency is measured from a **warm** snapshot
(kernel + Spring context + JIT). A cold snapshot captured pre-JIT
still forks in 2–7 ms, but the guest then has to redo the JIT
warmup before signalling ready. Snapshot after warming the workload,
not before. See [Benchmarking](benchmarking.md).

## Operator reconciliation does not update a workload

The operator now lives in the sibling repository
[ip888/rust-nano-vm-k8s](https://github.com/ip888/rust-nano-vm-k8s); build
it from there. Confirm the CRDs are installed
(`kubectl get crd nanovmdeployments.nanovm.app`) and the operator
Deployment is `Available`. Logs live in
`kubectl logs -n <ns> deploy/nanovm-operator`.

See the [Operator guide](operator-guide.md).
