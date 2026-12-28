# Java fork-entropy verification procedure (real KVM, laptop)

Closes the laptop-side check required to move G4 from "partially mitigated"
to "mitigated" in `docs/threat-model.md`, specifically the "Java SecureRandom
differs between forks" line.

The procedure is run manually from the "Verify real KVM on the laptop"
thread. It touches only files under the user's home and `/tmp`; it writes
no network and installs nothing beyond what `tools/java-demo/run.sh`
already needs.

## What we are proving

- The Spring Boot starter in `clients/java-fork-hook-spring-boot-starter`
  wires `ForkIdWatcher` + `SecureRandomReseeder` with no application code.
- After a warm snapshot is restored, two independent forks see **different**
  `SecureRandom` output for **both** the default provider and `SHA1PRNG`,
  despite starting from byte-identical heap state.
- `SHA1PRNG` is the algorithm that captures state in the snapshot; the
  default provider usually reads `/dev/urandom` on demand and would differ
  across forks even without the hook. Both are checked because only the
  `SHA1PRNG` result demonstrates that the reseed fired.

Hook correctness **without KVM** is already covered by the CI integration
test `EntropyProbeIntegrationTest`, which boots the probe application
on the CI runner, writes a `fork_id` file, and asserts that both
`tag=fork provider=sha1prng` and `tag=fork provider=default` lines
appear with the new id. If that test is red, do not run this procedure
— fix the hook first.

## What you need on the laptop

- The engine checkout at `main` with the Java-cold-start PRs merged.
- `tools/java-demo/run.sh` has already passed on this host at least once.
  That confirms the kernel build, rootfs build, jailer, and VMM paths
  work. This procedure reuses the same kernel.
- About 2 GiB of free space under `$HOME/.local/state/nanovm/` for the
  snapshot files (that is the new default since 2026-12-26; override
  with `NANOVM_SNAPSHOT_DIR` if needed).
- No JDK on the laptop — the probe fat-jar comes from CI.

## Steps

### 1. Download the probe fat-jar from CI

On GitHub Actions, find the latest green run of the `Java 17 SDK` job
on `main`. It uploads an artifact named `nanovm-entropy-probe-jar`
(about 20 MiB) containing `nanovm-entropy-probe.jar`.

```sh
RUN_ID=$(gh run list -w ci.yml -b main \
    --json databaseId,conclusion,headBranch \
    --jq '.[] | select(.conclusion == "success") | .databaseId' \
    | head -1)
gh run download "$RUN_ID" -n nanovm-entropy-probe-jar -D /tmp/probe
# -> /tmp/probe/nanovm-entropy-probe.jar
```

If `gh` is not available, download the artifact from the Actions UI.

### 2. Build the probe initramfs (one command)

```sh
tools/java-rootfs-entropy-probe.sh /tmp/probe/nanovm-entropy-probe.jar
# -> tools/java-rootfs/cache-entropy-probe/initramfs.cpio.gz
```

The script copies `tools/java-rootfs/` into a scratch directory, swaps
the Petclinic builder stage for a direct `COPY` of your probe jar, and
rebuilds the initramfs through the normal `tools/java-rootfs/build.sh`
path. The probe's embedded Tomcat listens on `:8080` and exposes
`/actuator/health`, so the unchanged `warmup.sh` sees the TCP socket
open and `/actuator/health` respond 200 exactly as against Petclinic.

The build needs Docker + buildx, `cpio`, `gzip`, and the host side of
`tools/java-rootfs/fetch.sh` (Oracle JDK tarball) in the cache.

### 3. Warm-snapshot the probe guest and fork twice

```sh
mkdir -p /tmp/entropy-logs
cargo run --release --features kvm --bin nanovm-jvm-bench -- \
    --kernel tools/kernel/cache/bzImage-jvm \
    --initramfs tools/java-rootfs/cache-entropy-probe/initramfs.cpio.gz \
    --snapshot-at warm \
    --forks 2 \
    --warmup 0 \
    --memory-mib 1024 \
    --serial-dump-dir /tmp/entropy-logs
```

`--serial-dump-dir` writes one serial transcript per fork as
`warm-<idx>.log`. The probe writes lines of the form:

```
NANOVM_ENTROPY_PROBE tag=initial  provider=default  hex=...
NANOVM_ENTROPY_PROBE tag=initial  provider=sha1prng hex=...
NANOVM_ENTROPY_PROBE tag=fork=<uuid> provider=default  hex=...
NANOVM_ENTROPY_PROBE tag=fork=<uuid> provider=sha1prng hex=...
```

### 4. Compare

```sh
grep NANOVM_ENTROPY_PROBE /tmp/entropy-logs/warm-0.log /tmp/entropy-logs/warm-1.log
```

Pass criteria (all three must hold):

- The two `provider=sha1prng tag=fork=...` hex strings differ from each
  other.
- The two `provider=default tag=fork=...` hex strings differ from each
  other (sanity check; expected to pass regardless of the hook because
  `NativePRNG` reads `/dev/urandom` on demand).
- Each fork's `sha1prng` hex differs from the `provider=sha1prng
  tag=initial` hex recorded by the golden guest.

**If any `sha1prng` pair matches, the reseed path is broken on real
KVM.** Capture both logs and attach them to the "Finish Java cold start
for release" thread; do not mark G4 as mitigated.

### 5. Record the result

- On success: update `docs/threat-model.md` G4 entry (the "SecureRandom
  differs between forks" line) to `verified on <hostname>, <date>, kernel
  <uname -r>`.
- On failure: file both logs plus the fork_id values from each guest's
  `/run/nanovm/fork_id` (reachable through `nanovm exec` on the restored
  guest if it is still alive). The usual culprit is a watcher thread
  that never started, which the Spring Boot starter's
  `ContextRefreshedEvent` hook should cover but is worth double-checking.

## Notes

- `SecureRandom.nextBytes` with the default provider on OpenJDK 17+ on
  Linux resolves to `NativePRNG`, which reads `/dev/urandom` on demand.
  Two forks of a snapshot will almost always see different default-
  provider bytes even if the reseeder never fires — that is why the
  `sha1prng` comparison is the real test.
- The probe writes to stdout, which the guest-agent forwards to the
  serial console; `--serial-dump-dir` persists that transcript so step 4
  does not depend on a live guest.
- The entropy-probe application depends on `spring-boot-starter-web`
  deliberately. The fork hook's watcher thread is a daemon; a non-web
  Spring Boot app would exit about 0.2 s after startup and the probe
  would never see any fork. The same caveat applies to any
  non-web Spring Boot application a customer wants to protect with
  the hook — see the starter README.

## Reproduce a notification before JVM startup

This optional regression test captures the probe immediately after agent
startup. The guest waits up to ten seconds for a real host ID before
launching Java. Its trace must show the ID before the JVM starts, both
matching provider callbacks, HTTP health 200 and full readiness. The
standard warm verification above remains necessary for cross-fork checks.

Run from the repository root on an idle KVM host with the same build
prerequisites as above and space for the snapshot. Use jars built from
the same revision. The command writes a separate probe image and keeps
the host acknowledgment deadline in force.

```bash
set -euo pipefail
tools/java-rootfs-entropy-probe.sh \
  clients/java-fork-hook-entropy-probe/target/nanovm-entropy-probe.jar --before-jvm
out="$(mktemp -d)"
cargo run --locked --release -p bench --features kvm --bin nanovm-jvm-bench -- \
  --kernel tools/kernel/cache/bzImage-jvm \
  --initramfs tools/java-rootfs/cache-entropy-probe/before-jvm.cpio.gz \
  --snapshot-at cold --memory-mib 1536 --forks 1 --warmup 0 \
  --warmup-secs 150 --hold-fork-secs 5 --serial-dump-dir "$out"
python3 -I tools/java-demo/early_probe.py check "$out/cold-0.log"
```

Require both commands after image creation to succeed. The bench enforces
the matching acknowledgment. The trace checker alone cannot establish
that the host gate passed. Keep this instrumented image for tests only.
Its capture point and artificial wait make it unsuitable for timing claims.
