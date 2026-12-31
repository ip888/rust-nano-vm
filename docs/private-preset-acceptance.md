# Private console and release acceptance

This is a proposed acceptance protocol for X4 and X5. The existing
[local session](local.md) is the engine reference. There is no public
trial service. The [portable demo](portable.md) remains a simulation.

## First private preset

Start with a single local operator and the verified Linux x86-64 Rust
worker. The web client can request the preset, check status and cancel.
Keep all file paths, worker IDs, snapshot handles, command selection and
credentials on the operator's machine. Never proxy arbitrary engine
requests, upload binaries or accept shell text from the browser.

1. Bind only to loopback. Reject unexpected Host and Origin and require
   authentication and a per-session anti-CSRF token for changes. Keep
   the engine credential and private session directory outside web assets.
   Disable cross-origin access, remote navigation and request-body logging.
2. Before starting an engine, match the release digest against the
   operator's allowlist, verify the bundle and installed guest hashes,
   run doctor and check disk, memory and pressure. Reject unverified
   changes even when the preset name is unchanged.
3. Initially allow one active session per host, no queue, one snapshot,
   one worker per request and three workers total per session. Use a
   120-second session deadline and a 30-second idle limit. These are
   proposed limits for the first private trial. Refuse excess work before
   allocating resources. Recheck capacity immediately before each fork.
4. Associate every request with its authenticated operator, session and
   idempotency key. Return the previous outcome for the same request.
   Reject conflicting reuse. Never expose another session's status,
   timings or error details. Return a minimal result containing only
   fixture, counter, an opaque instance identifier and timings.
5. Bound the worker lifetime independently of the browser. On disconnect,
   expiry, explicit cancellation or operator shutdown stop admission,
   close session input and verify guest and snapshot inventories. If the
   deadline expires, terminate only the owned process group. Refuse new
   sessions until an operator resolves any residual resources. Delete
   private state after verified cleanup. Keep only redacted aggregate
   diagnostics and record the retention policy before a shared trial.

## Required tests

| Case | Expected evidence |
|---|---|
| Invalid auth, Origin, Host, CSRF token, preset or digest | Rejection before engine creation and zero KVM handles |
| Overlapping clients, duplicate commands and a fourth worker | No data from another session, no duplicate fork and no over-admission |
| Three useful results | Three distinct instance IDs, WarmSeed counter one in every worker, snapshot reused, empty inventory on stop |
| Cancel during setup, capture and restore | Bounded completion, process, file, socket and descriptor inventory back to baseline |
| Injected cleanup failure and operator stop | Admission blocked, actionable operator error, no automatic restart |
| Fresh local installation | Archive and SBOM verified, doctor and setup pass, first result and teardown measured including cold preparation |

Review the [threat model](threat-model.md) before any service trial.
Public exposure or provisioning requires a separate decision and review.

## Release and triage checklist

For each OS, CPU and distribution record the archive name and SHA-256,
tag, source commit, signing identity or unsigned status, native runner,
command and exit code. Record macOS notarization and Windows publisher
verification separately. Never ask users to disable OS checks. Link to
the matching build and repeat on a clean account. Record Intel and AMD
separately. For a remote trial retain strict SSH verification and run
the [remote acceptance gate](workload-roadmap.md) on two authorized hosts.

A report should include the command, phase, expected and observed state,
host kernel and CPU, memory headroom, pressure and cleanup result. Remove
tokens, keys, personal paths, guest memory and application records. Route
credential, isolation and integrity failures privately to the project maintainers.
Treat incorrect downloads, state mixing
and cleanup failures as release blockers. For timing regressions include
every trial, first and later forks separately, preparation, readiness,
first useful result, teardown and a comparable baseline.
