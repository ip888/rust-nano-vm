# Local KVM sessions

Start with the [verified download](../README.md#quick-start-from-the-linux-download)
or follow these steps with an existing Linux x86-64 bundle containing this file. Earlier archives
without `local/session.py` cannot run these commands. Verify the archive
and checksum from a trusted release before extraction. Work as a regular
user. Extract with `umask 077` in a private directory. Change into the
extracted directory and run `./nanovm` from there. Keep the files together.

You need Linux x86-64, access to KVM, Python 3.11+ with lzma, glibc 2.34+, libgcc,
and free space in `/var/tmp`. Allow at least 2 GiB each of available RAM
and disk. The default sample uses one vCPU and 192 MiB per guest.
No Docker, account, cloud service, compiler or repository checkout is needed.

```bash
sha256sum --check --strict SHA256SUMS
./nanovm local doctor
./nanovm local setup
./nanovm local run
```

Setup downloads [one Debian BusyBox package](https://deb.debian.org/debian/pool/main/b/busybox/busybox-static_1.37.0-6+b9_amd64.deb)
over HTTPS and checks both the package and executable SHA-256 before
writing `guest/busybox`. For offline setup use `setup --package /path/to/package.deb`
with that exact file. No system install or package scripts. The sample
and guest agent are included. Run and session use only local resources.

Expect JSON Lines on stdout. Diagnostics go to stderr. A successful sample
reports prepare, snapshot, scale, status and stop. Each child reports its
own `fork_id`, `"fixture": "WarmSeed"` and `"counter": 1`. The controller
checks the inherited fixture, fresh identity, fork acknowledgment and
independent result before deleting each guest. Final status shows zero
guests and one reusable snapshot. Stop reports `"cleaned": true` only
after cleanup. Require exit code zero.

## Keep an app running

This section requires a development package containing `local/managed.py`.
The public v0.0.4-rc2 archive supports the foreground commands above.
Use a trusted archive and verify its SHA-256 against a separately obtained
digest **before** extraction. Use the private directory and Linux x86-64
prerequisites above. Admission requires at least 4 GiB of free swap, even
with ample RAM. For two guests allow two available CPUs and extra free
memory and disk. ARM64 Linux, macOS and Windows cannot run these local
KVM commands. Portable checks do not boot guests.

From inside the extracted directory, run the first two commands to start.
The remaining three resize, inspect and stop the app.

```bash
./nanovm app setup --download
./nanovm app run sample
./nanovm app scale sample --instances 2
./nanovm app status
./nanovm app stop sample
```

For offline setup replace the first command with
`./nanovm app setup --package /path/to/package.deb` using the pinned
Debian file above. Once installed, `./nanovm app setup` rechecks it.
Setup verifies the package files and host. It never installs system packages.
The sample uses private Unix sockets. Each guest must return its own fork ID,
acknowledge the fork and produce the expected first result before it counts
as ready. Repeating the same run checks the existing guests. To check one
result and exit immediately use `./nanovm app run sample --once` instead.

Keep the extraction on a private local filesystem. Use one extraction per
account and do not move, copy, edit or remove it during use. A local supervisor
holds the guests and snapshot after the command exits. It stores ownership and
reservations in `.nanovm` and temporary state in a private directory under
`/var/tmp`. This is a local session with no automatic restart. After interruption,
use `./nanovm app status sample` to check or reconcile the session. An interrupted
record reports an error once. Run again to start a fresh session. Stop is safe
to repeat. Check status after a timeout before issuing another command.

Choose 1, 2 or 4 total instances. To return to one use
`./nanovm app scale sample --instances 1`. Admission checks CPU, guest memory,
worker overhead, available disk, swap and host pressure. Exit 75 means inspect
the limiting resource and actual ready count. Lower the target or wait for
resources. To change an app budget, stop it first and use `--budget-mib` on run.
Each package accounts for its own reservations and observes host capacity.
There is no global scheduler across separate packages.

Use `./nanovm app status --json --non-interactive` for one JSON result on
stdout. The commands never prompt. Successful commands return 0. Interruption
during startup returns 130 and a command deadline returns 124. Errors return
nonzero. Treat guest readiness or identity failures as reasons to stop and
inspect the app before retrying. A session may shut down if host pressure
becomes unsafe or the controller loses track of a guest.

For a trusted [snapshot-safe application](#bring-a-trusted-application)
use a new name and supply its pinned executable hash. For example,
`./nanovm app run web --binary ./web --sha256 "$APP_SHA256" --allow-loopback --once`
checks HTTP 200 on guest port 8080. Loopback ports are accessible to other
local users, so use this only on a private host. A local manifest can also
use the verified runtime and OCI options described below. Only use
`--warm-seed` for a worker implementing the exact sample file protocol.
An HTTP readiness check does not validate business results. Never include
credentials or active external sessions in a warm image.

## Reuse a snapshot

Run `./nanovm local session` and type one command per line, or paste this
whole block on a host with two available CPUs and enough memory.

```bash
./nanovm local session <<'END'
prepare
snapshot
scale
scale --workers 2
status
stop
END
```

Prepare packs the app and starts an authenticated loopback control plane.
Snapshot boots one parent, waits for readiness, captures it and deletes
the parent. Each scale runs one fresh child per worker in a bounded
batch. The limit is 1 (default), 2 or 4 within CPU and memory headroom.
Status in this example should report three forks. The snapshot lives only
in this foreground session. Stop, EOF, Ctrl-C, SIGTERM or a command error
ends the session and requests teardown. No persistent daemon. The advanced
`nanovm snapshot` and `nanovm stop` still address server-side IDs.

Times are microseconds. Parent readiness starts at VM creation, snapshot
time covers the API request. Fork API, readiness and result clocks each
start at the fork request and overlap. Custom applications return readiness
data only. Application correctness requires your own checks.

## Bring a trusted application

The package accepts Linux amd64 ELF executables. It does not bundle a JVM,
Python or Node.js. Passing a JAR or script as `--binary` or naming it as the
manifest executable cannot start those runtimes. Try `./nanovm app run sample`
after setup to check the host. For a JVM guest, follow the separate
[Java Quickstart from source](https://github.com/ip888/rust-nano-vm/blob/main/docs/java-cold-start-quickstart.md)
to build the guest image with its runtime and fork hook.

```bash
./nanovm local run --binary ./my-server --port 8080
./nanovm local session --manifest ./app.json
```

Use a trusted static Linux amd64 ET_EXEC up to 32 MiB. The first form
expects an HTTP service listening on all guest interfaces that returns
200 and a short UTF-8 body for GET / on port 8080 by default. Use a
side-effect-free probe and close the connection. The second form accepts
the [static manifest](https://github.com/ip888/rust-nano-vm/blob/main/docs/static-quickstart.md#supply-your-own-executable).
For a service with a configuration fixture alongside the executable, use

```json
{"binary":"my-server","args":["/data/example.txt"],"fixtures":["example.txt"],"guest_port":8080}
```

For a file worker see `sample/rust.json`. Write readiness under `/tmp`
and atomically publish the current `/run/nanovm/fork_id` to
`/tmp/fork-ack` on each restore. A ready file alone can be inherited.
Both probes must return at most 4096 bytes of UTF-8. Keep output nonsecret.
Only the built-in demo sends a job and checks the counter.

Use idle, snapshot-safe applications with no embedded credentials, cached
random secrets, active connections or pending side effects at capture.
No arbitrary dynamic ELF, untrusted code, network service deployment or
production isolation claim. Keep the bundle under your control. Delete
the extracted directory when finished if you no longer need it.

## Troubleshooting

- Setup cannot download BusyBox — check network access to Debian and
  try the offline package option above. Keep checksum verification enabled.
- Host library error — check `getconf GNU_LIBC_VERSION`. For older hosts
  use the [source build](static-quickstart.md#build-once).
- Device unavailable or permission denied — check virtualization and
  ask your administrator for KVM access. Never run the sample as root.
- Pressure or quota refusal — wait for available RAM and disk, then retry
  with one worker. Checks run before dispatch and cannot reserve resources.
- Startup or readiness deadline — check the binary type, port, fixture
  paths and acknowledgment. Use the advanced CLI for longer investigations.
- Missing or modified files — verify the archive again in a fresh directory.
  Unexpected host failure or SIGKILL can prevent cleanup. Check for surviving
  processes and private `/var/tmp/nanovm-*` directories before retrying.

## Guest kernel

The guest kernel uses the repository's Linux 6.12 OCI profile for trusted
developer examples. It is separate from the host kernel. See `guest/COPYING`,
`guest/GPL-2.0`, `guest/Linux-syscall-note` and `guest/kernel.config`.
The corresponding unmodified source is the separate `linux-6.12.tar.xz`
asset in the same release. To rebuild, put the verified source archive
in `tools/kernel/cache/` and run
`KERNEL_PROFILE=oci tools/kernel/build-tiny-kernel.sh` with the Linux build
dependencies listed in the script. The script includes the SHA-256 pin.

## Verify an application in a source candidate

These options require a newly staged build whose `./nanovm local run --help`
lists them. The published v0.0.4-rc2 session supports the static workflow
above. For a portable project directory put the manifest, executable and
declared fixtures together. Use a trusted SHA-256 from your build records.

```sh
./nanovm local run --manifest /project/app.json --sha256 "$APP_SHA256" --budget-mib 512
./nanovm local run --manifest /project/app.json --runtime-dir /project/glibc --sha256 "$APP_SHA256"
./nanovm local run --manifest /project/app.json --oci-layout /project/image --oci-digest "$MANIFEST_DIGEST"
```

The application hash covers the ELF bytes packed inside the guest. For
`--binary` supply a trusted static server. The manifest permits a limited
dynamic profile using the exact pinned Linux amd64 loader and libraries
in a flat private directory. Add `--runtime-dir` also for dynamic OCI input.
The OCI digest is the trusted `sha256:…` manifest identifier. Only the
local application profile (1–8 uncompressed layers, up to 40 MiB total) is accepted. No registry pulls,
host library discovery, arbitrary rootfs or container entrypoint execution.
The caller must verify the manifest, dependencies and fixture provenance.
Use private files without set-ID or world-write permissions.

Optional `--budget-mib` reserves guest memory plus at least 64 MiB per
worker and checks host pressure before boot and scale. A denied batch
reports a JSON capacity event with available slots and retry guidance
and exits 75. Reduce workers or wait for headroom. With a budget, status
also reports the current capacity. A failed input check emits a JSON error
and exits nonzero before any guest boots. Use `session` with the same
options to issue multiple bounded scale commands.

### Check a workload before boot

In a source candidate with `--check`, validate application packaging
and host capacity. Verify the kernel and fleet binaries separately with
`sha256sum --check --strict SHA256SUMS`. Try the bundled sample first.

```sh
./nanovm local run --check --workers 2
./nanovm local run --check --workers 2 --budget-mib 640 --manifest /project/app.json --sha256 "$APP_SHA256"
```

Read the JSON `capacity` event on stdout. `READY` means the requested
width fits at this instant. The check opens no fleet, starts no guest and
holds no reservation. Omit `--check` to run. Keep `--budget-mib` for
admission during execution. If omitted during a check, the budget defaults
to the worker count multiplied by (guest MiB + 64). The check always
applies admission pressure thresholds, even for an unbudgeted preview.
When only part of the requested width fits, check `available_slots` and
`reason` for the limiting resource. For example, a two-worker request
with one free slot can report `ram` or `disk`. A budget refusal exits 75 and reports `minimum_budget_mib`. Reduce width
or adjust the budget within your host limits. Temporary pressure returns
a positive retry delay. A failed host or input check exits 1. Interrupting
the controller emits `cancelled` and exits 130.
