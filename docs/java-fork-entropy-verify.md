# Java fork-entropy verification procedure (real KVM, laptop)

Closes the laptop-side check required to move G4 from "partially mitigated"
to "mitigated" in `docs/threat-model.md`, specifically the "Java SecureRandom
differs between forks" line.

The procedure is run manually from the "Verify real KVM on the laptop"
thread. It touches only files under the user's home and
`$XDG_STATE_HOME/nanovm/`; it writes no network and installs nothing beyond
a per-user JDK unpack.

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

## What you need on the laptop

- The engine checkout at `main` with PR 426's merge commit `c2c6942` (or
  any newer merge) present. No JDK is needed on the laptop: CI builds the
  probe fat-jar and uploads it as an artifact.
- About 4 GiB of free space under `$HOME/.local/state/nanovm/`. Since PR 427
  the snapshot dir defaults there; the old `/tmp/nanovm-snapshots` path
  blows a tmpfs quota writing a 2 GiB VM.

## Steps

### 1. Fetch the probe fat-jar from CI

On GitHub Actions, find the latest green run of the `Java 17 SDK` job on
`main`. It uploads an artifact named `nanovm-entropy-probe-jar` containing
`nanovm-entropy-probe.jar` (about 10 MiB). Download it:

```sh
gh run list -w ci.yml -b main --json databaseId,conclusion \
    --jq '.[] | select(.conclusion == "success") | .databaseId' \
    | head -1 \
    | xargs -I{} gh run download {} -n nanovm-entropy-probe-jar -D /tmp/
# -> /tmp/nanovm-entropy-probe.jar
```

If `gh` is not available, download the artifact from the Actions UI
manually. No JDK install, no Maven, no network beyond GitHub.

### 2. Build a probe rootfs

Copy `tools/java-rootfs/` to a scratch directory, then make two edits:

- In `Dockerfile`, the Petclinic jar is built by the `petclinic-builder`
  stage and copied as `/petclinic.jar` into the final image. Replace that
  stage's content (or edit the `COPY --from=petclinic-builder` line in the
  final stage) to drop the downloaded probe jar in place of `/petclinic.jar`.
  The simplest patch: delete the `petclinic-builder` stage, add
  `COPY nanovm-entropy-probe.jar /petclinic.jar` directly in the final
  stage, and copy the downloaded jar into `tools/java-rootfs/` (next to
  `Dockerfile`) before building.
- In `warmup.sh`, replace the warmup loop with `sleep 2` — the probe does
  not need JIT.

Rebuild:

```sh
tools/java-rootfs/build.sh
# emits cache/initramfs.cpio.gz
```

### 3. Warm-snapshot the probe guest and fork twice

`nanovm-jvm-bench` boots, warms, snapshots, and forks in one invocation.
`--snapshot-at warm --forks 2` is enough:

```sh
mkdir -p /tmp/entropy-logs
cargo run --release --features kvm --bin nanovm-jvm-bench -- \
    --kernel tools/kvm-images/cache/vmlinux \
    --initramfs tools/java-rootfs/cache/initramfs.cpio.gz \
    --snapshot-at warm \
    --forks 2 \
    --warmup 0 \
    --memory-mib 1024 \
    --serial-dump-dir /tmp/entropy-logs
```

`--serial-dump-dir` writes one serial transcript per fork as
`<phase>-<idx>.log` (here, `warm-0.log` and `warm-1.log`). Set
`NANOVM_SNAPSHOT_DIR=$HOME/.local/state/nanovm/snapshots-entropy` to
override the snapshot dir default and keep this run isolated from other
benches.

Each per-fork log contains two lines per lifecycle event:

```
NANOVM_ENTROPY_PROBE tag=initial  provider=default  hex=...
NANOVM_ENTROPY_PROBE tag=initial  provider=sha1prng hex=...
NANOVM_ENTROPY_PROBE tag=fork=<uuid> provider=default  hex=...
NANOVM_ENTROPY_PROBE tag=fork=<uuid> provider=sha1prng hex=...
```

### 4. Compare

Extract the four hex strings:

```sh
grep NANOVM_ENTROPY_PROBE /tmp/entropy-logs/warm-0.log /tmp/entropy-logs/warm-1.log
```

Pass criteria (all three must hold):

- The two `provider=sha1prng tag=fork=...` hex strings differ from each
  other.
- Each `provider=sha1prng tag=fork=...` string differs from the
  `provider=sha1prng tag=initial` string recorded on the golden guest.
- The two `provider=default tag=fork=...` strings differ from each other
  (sanity check; expected to pass regardless of the hook).

**If the two `sha1prng` fork strings match, the reseed path is broken.**
Capture both logs and attach them to the "Finish Java cold start for
release" thread; do not mark G4 as mitigated.

### 5. Record the result

- On success: update `docs/threat-model.md` G4 entry (the "SecureRandom
  differs between forks" line) to `verified on <hostname>, <date>, kernel
  <uname -r>`.
- On failure: file the fork_id values from each guest's `/run/nanovm/fork_id`
  along with both logs. The usual culprit is a watcher thread that did not
  start, which the starter's `ContextRefreshedEvent` hook should cover but
  is worth double-checking.

## Notes

- `SecureRandom.nextBytes` with the default provider on OpenJDK 17+ on
  Linux resolves to `NativePRNG`, which reads `/dev/urandom` on demand.
  Two forks of a snapshot will almost always see different default-provider
  bytes even if the reseeder never fires — that is why the `sha1prng`
  comparison is the real test. The default-provider comparison is kept as
  a sanity check that the probe itself is working.
- The probe writes to stdout, which the guest-agent forwards to the serial
  console. If a future rootfs suppresses serial output, write to a file
  under `/run/nanovm/` instead; the host collects that directory with the
  snapshot artefact.
