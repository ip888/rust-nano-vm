# Java fork-entropy verification procedure (real KVM, laptop)

Closes the laptop-side check required to move G4 from "partially mitigated"
to "mitigated" in `docs/threat-model.md`, specifically the "Java SecureRandom
differs between forks" line.

The procedure is run manually from the "Verify real KVM on the laptop"
thread. It touches only files under the user's home and `/tmp`; it writes no
network and installs nothing.

## What we are proving

- The Spring Boot starter in `clients/java-fork-hook-spring-boot-starter`
  wires `ForkIdWatcher` + `SecureRandomReseeder` with no application code.
- After a warm snapshot is restored, two independent forks see **different**
  `SecureRandom.nextBytes(byte[32])` output, despite starting from
  byte-identical heap state.
- If either fork reseed path were broken, the two hex strings would match.

## Prerequisites

1. The reference Petclinic flow has already passed on this host —
   `tools/java-demo/run.sh --forks 3` produced a snapshot and three forks,
   each serving `/vets.html`. If not, run that first; this procedure assumes
   the engine side works.
2. JDK 17+ on the host.

## Steps

### 1. Build a one-file probe application

The probe is a trivial Spring Boot application whose only job is to log a
hex-encoded 32-byte `SecureRandom` sample on every fork event. Save as
`EntropyProbeApplication.java` under a scratch directory and build a fat jar
with Maven or Gradle; depend on
`app.nanovm:nanovm-fork-hook-spring-boot-starter:0.0.3`:

```java
@SpringBootApplication
public class EntropyProbeApplication {
    public static void main(String[] args) { SpringApplication.run(EntropyProbeApplication.class, args); }

    @Bean SecureRandom appRandom() { return new SecureRandom(); }

    @Bean ApplicationRunner logInitial(SecureRandom r) {
        return a -> dump("initial", r);
    }

    @Bean ForkListener logOnFork(SecureRandom r) {
        return e -> dump("fork=" + e.forkId(), r);
    }

    static void dump(String tag, SecureRandom r) {
        byte[] b = new byte[32];
        r.nextBytes(b);
        StringBuilder sb = new StringBuilder();
        for (byte x : b) sb.append(String.format("%02x", x));
        System.out.println("NANOVM_ENTROPY_PROBE tag=" + tag + " hex=" + sb);
    }
}
```

### 2. Build a rootfs with the probe

Copy `tools/java-rootfs/` to a scratch directory, replace the Petclinic JAR
with the probe jar, and simplify `warmup.sh` to a `curl 127.0.0.1:8080/actuator/health`
loop (the probe does not need JIT). Rebuild:

```sh
tools/java-rootfs/build.sh
```

### 3. Warm-snapshot the probe guest

```sh
sudo cargo run --release --features kvm --bin nanovm-jvm-bench -- \
    --kernel tools/kvm-images/cache/vmlinux \
    --initrd /path/to/entropy-probe-initramfs.cpio.gz \
    --mode warm \
    --snapshot /tmp/nanovm-entropy-warm \
    --forks 0
```

This captures the initial `dump("initial", r)` line in the guest serial
console output under the bench's log directory. Keep that hex string; it is
the baseline.

### 4. Fork twice and collect the two hex strings

```sh
sudo cargo run --release --features kvm --bin nanovm-fork-bench -- \
    --snapshot /tmp/nanovm-entropy-warm \
    --forks 2
```

The bench captures each forked guest's serial output. In each captured log,
find the `NANOVM_ENTROPY_PROBE tag=fork=<uuid> hex=...` line.

### 5. Compare

- The two fork hex strings must differ from each other.
- Each must differ from the "initial" hex string from step 3.

If any pair matches, the reseed path is broken. Capture both logs and attach
them to the "Finish Java cold start for release" thread; do **not** mark G4
as mitigated.

### 6. Record the result

- On success: update `docs/threat-model.md` G4 entry (the line about
  SecureRandom differing between forks) to "verified on `<hostname>`,
  `<date>`, kernel `<uname -r>`".
- On failure: file the failing fork_id values and the `fork_id` file atime
  from each guest (`/run/nanovm/fork_id`); the usual culprit is a watcher
  thread that did not start, which the starter's `ContextRefreshedEvent`
  hook should cover but is worth double-checking.

## Notes

- `SecureRandom.nextBytes` with a default provider on OpenJDK 17+ on Linux
  resolves to `NativePRNG`, which reads `/dev/urandom` on demand. Even
  without the reseeder the two forks will usually differ because
  `/dev/urandom` draws post-restore. **To exercise the SHA1PRNG path**,
  change the probe to `SecureRandom.getInstance("SHA1PRNG")` — that is the
  provider where captured state would otherwise persist across forks.
- The probe prints to stdout, which the guest-agent forwards to the serial
  console. If your rootfs suppresses serial output, write to a file under
  `/run/nanovm/` instead; the host collects that directory with the
  snapshot artefact.
