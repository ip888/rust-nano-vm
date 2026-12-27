# Kubernetes operator

The `nanovm-operator` and its deploy manifests have moved to the sibling
repository: [ip888/rust-nano-vm-k8s](https://github.com/ip888/rust-nano-vm-k8s).

The operator reconciles two CRDs — `NanoVMSnapshot` and `NanoVMDeployment`
— against the `control-plane` HTTP API served by this repository. See
that repository's README for install, configuration, and release notes.

Why it lives separately: it is the only component that pulls the
`kube-rs` / `k8s-openapi` tree, which is large and has its own release
cadence. Splitting it keeps the engine's dependency graph tight and
lets the two tag independently. The operator tracks this engine via a
pinned `git` revision of `vm-core` and `vmm-ipc`.
