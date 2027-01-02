# nanovm-fork-hook

A tiny Java library that watches `/run/nanovm/fork_id` and re-seeds your
long-lived `SecureRandom` instances when the VM is forked from a snapshot.
Closes the userspace half of gap **G4** (fork-time entropy / secret rotation)
from `docs/threat-model.md` for Spring Boot, Micronaut and Quarkus workloads.

## Why this exists

A snapshot captures JVM memory verbatim. Every fork restored from one snapshot
starts with byte-identical `SHA1PRNG` state, cached DRBG seeds and `java.util.Random`
seeds. The host-side `ReseedEntropy` RPC re-seeds the **kernel** CRNG, but
`SHA1PRNG` and `DRBG` seed themselves **once at instantiation** and do not
re-read `/dev/urandom` on each draw — so a fresh kernel pool alone is not
enough. This library plugs that gap in your application process.

See `docs/fork-entropy-design.md` for the full design and the per-algorithm
table of actions.

## Usage

```java
import app.nanovm.forkhook.ForkIdWatcher;
import app.nanovm.forkhook.SecureRandomReseeder;

SecureRandomReseeder reseeder =
    new SecureRandomReseeder().register(appSecureRandom).register(cachedDrbg);

ForkIdWatcher watcher =
    ForkIdWatcher.ofDefault()                // reads /run/nanovm/fork_id
                 .addListener(reseeder)
                 .addListener(e -> log.info("nanovm fork {} — reseeded", e.forkId()));
watcher.start();
// close on shutdown; the watcher thread is a daemon.
Runtime.getRuntime().addShutdownHook(new Thread(watcher::close));
```

For a cached `SHA1PRNG` that your code holds a direct reference to, replace it
rather than re-seed in place, because the algorithm's state is a SHA-1 chain
that cannot shed the captured snapshot state:

```java
SecureRandom fresh = SecureRandomReseeder.freshSHA1PRNG();
```

## What this library does not do

- It does not touch `java.util.Random` / `ThreadLocalRandom` — those are not
  cryptographic and are the application's responsibility.
- It does not rotate in-RAM secrets (session keys, JWT signing material).
  Applications that cache those from `/dev/urandom` at startup must do that
  themselves on the fork event.
- It does not provide a Spring Boot / Micronaut / Quarkus starter yet. Each
  framework can wrap the watcher as a bean in a follow-up PR; the shape of
  this core is deliberately framework-agnostic.

## Requirements

- JDK 17+ (for `DrbgParameters` and `Files.readString`).
- The nanovm guest-agent in your rootfs (it writes `/run/nanovm/fork_id`).

### Optional directory notifications

Use `ForkIdWatcher.withNotifications(Path.of(ForkIdWatcher.DEFAULT_PATH))`
in place of `ofDefault()` to request earlier wake-ups on file replacement.
Pass the actual guest path explicitly. Register the same listeners and close
the watcher on shutdown. This option can add a provider thread, descriptors
and CPU work. Measure the full guest lifecycle before adopting it.

The watcher reads the ID after registration and on each wake-up. It still
checks every 50 ms while idle and falls back to polling if the watch cannot
be registered or becomes invalid. Events may be coalesced. Always wait for
the matching acknowledgment before giving a restored guest work.

Register a `ForkHookDoneWriter` to publish acknowledgments after recovery
listeners succeed. If the current ID may already be present on startup,
use `startIncludingCurrent()`. A fresh start in that mode can deliver the
same ID again, so make recovery listeners safe to repeat.
