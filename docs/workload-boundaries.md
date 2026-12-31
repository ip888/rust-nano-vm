# Workload compatibility and next decisions

The current reference engine runs Linux x86-64 guests on Linux x86-64 KVM.
A snapshot includes guest memory and machine state. A remote system's state
does not roll back with the VM. Treat every external resource as a separate
lifecycle decision.

The [downloadable Quick Start](../README.md#quick-start-from-the-linux-download)
runs the bundled Rust worker. The [local CLI](local.md) also accepts
trusted binaries or manifests on the same static Linux amd64 path.
Use the separate example guides for managed runtimes.

## Compatibility matrix

| Input | Current route | Acceptance boundary |
|---|---|---|
| Go static amd64 HTTP service | [Binary QuickStart](static-quickstart.md) | Idle listener with accepted connections closed, immutable fixture, independent counters |
| Rust static amd64 musl worker | [Binary QuickStart](static-quickstart.md) | File readiness, explicit fork acknowledgment, private local jobs |
| Other static Linux amd64 ET_EXEC | Same narrow packer | Check kernel syscalls, application readiness and restore behavior for each program |
| Python and Node.js | [Catalogue demos](../tools/demo/README.md) | Trusted local images, separate kernel profiles, volatile state |
| Java | [Petclinic](java-cold-start-quickstart.md) | JDK 21, explicit fork hook and independent H2 writes |
| Dynamic ELF or general OCI image | Design only | Loader, libraries, platform and per-image policies still needed |
| ARM64, macOS or Windows native VM host | Outside this release | No cross-architecture resume or native desktop backend |
| Browser client, WASI or process checkpoint | Design only | Distinct execution and trust models |

## Restore contract

Before capture, quiesce background work, drain accepted sockets and transactions,
and remove credentials. Exclude externally visible writes until the child has a
new identity, refreshed randomness, a checked clock and an explicit readiness
signal. Reopen files and devices that refer to external resources. Reconnect
database pools and brokers using per-child credentials. Test idempotency and
cancellation against a disposable service. If an application cannot pause or
fence these effects, start it cold. An HTTP 200 response cannot establish
correctness by itself.

## Proposed sequence and stop conditions

1. **Linux packaging.** Start with one requested dynamic executable and a
   pinned matching root filesystem. Resolve the interpreter, transitive
   libraries, runtime-loaded plugins, NSS, time zone and certificate data
   inside that filesystem. Do not execute a submitted loader on the host.
   For OCI, select a platform manifest by digest. Apply layer order, whiteouts,
   ownership, working directory and the exec argument vector. Reject escapes,
   special files, host mounts, unsafe links and oversized expansion. Keep
   the agent and init under runtime control. Advance after deterministic
   rebuilds, provenance and license review, negative extraction tests and
   two real KVM workloads with independent writes and teardown.
2. **Remote clients.** Keep the Linux engine on an approved host. macOS,
   Windows and browser clients could submit an authorized artifact digest,
   follow a job and delete it via a separately secured service. Require
   transport authentication, scoped authorization, quotas, short retention,
   revocation and cleanup on disconnect. Run a tenant isolation and recovery
   review before any public endpoint. The browser is a UI. Native binaries
   execute on the Linux engine.
3. **ARM64 experiment.** Require ARM64 hardware with usable KVM, a matching
   kernel and guest userspace, ARM boot and device-tree support, register
   handling, virtual interrupt controller and timer tests. Check capabilities
   through the [KVM API](https://docs.kernel.org/virt/kvm/api.html). Bind a
   snapshot to architecture, CPU feature contract, kernel, device state,
   runtime and image versions. Reject mismatches before allocation. First
   demonstrate same-host restore on ARM64, then test compatible host pairs
   and negative CPU cases. Rebuild from source or a matching OCI variant
   across architectures.
4. **Alternative experiments only with a distinct use case.** Evaluate
   [CRIU](https://criu.org/What_cannot_be_checkpointed) for cooperative
   Linux process trees with controlled file and socket dependencies. Compare
   checkpoint privileges, kernel coupling, failure recovery and total
   latency with a warm process. Evaluate [WASI](https://wasi.dev/) for
   software compiled to WebAssembly with explicit imports and limited host
   capabilities. Check toolchain coverage, runtime behavior and the required
   file and networking APIs. Neither path supplies a guest kernel or the KVM
   boundary. Require separate threat models and benchmark series before
   considering either path.
