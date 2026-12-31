---
title: Kubernetes operator
---

# Kubernetes operator

The `nanovm-operator` has moved to the sibling repository
[ip888/rust-nano-vm-k8s](https://github.com/ip888/rust-nano-vm-k8s). Its
install guide, CRD reference, and release notes live there.

The operator reconciles `NanoVMSnapshot` and `NanoVMDeployment` CRDs
against the `control-plane` HTTP API served by this repository. It
tracks the engine via a pinned `git` revision of `vm-core` and
`vmm-ipc`.
