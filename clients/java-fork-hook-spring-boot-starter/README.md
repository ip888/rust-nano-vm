# nanovm-fork-hook-spring-boot-starter

Spring Boot 3.x auto-configuration for [`nanovm-fork-hook`](../java-fork-hook/README.md).
Drop it on the classpath and a Spring Boot application running inside a nanovm
guest will re-seed every `SecureRandom` bean on every fork, with no application
code changes.

## Install

Maven:

```xml
<dependency>
  <groupId>app.nanovm</groupId>
  <artifactId>nanovm-fork-hook-spring-boot-starter</artifactId>
  <version>0.0.3</version>
</dependency>
```

Gradle (Kotlin DSL):

```kotlin
implementation("app.nanovm:nanovm-fork-hook-spring-boot-starter:0.0.3")
```

The starter pulls in `nanovm-fork-hook` transitively. It requires Spring Boot
3.x and JDK 17+.

## What it does

On context refresh, the starter:

1. Creates a `SecureRandomReseeder` bean and registers every `SecureRandom`
   bean in the context with it.
2. Creates a `ForkIdWatcher` bean that reads `/run/nanovm/fork_id`.
3. Attaches the reseeder plus any other `ForkListener` bean the application
   declares, then starts the watcher.
4. Closes the watcher on context shutdown (daemon thread, joined).

If the guest agent already published a fork ID before context refresh, the
starter processes it on the first poll. It clears the previous acknowledgment
at bean creation and writes the observed ID only after all recovery listeners
return successfully. If one throws, other listeners still run and the host
times out waiting for that ID. Subsequent IDs are handled independently. A JVM restart
can deliver the same ID again, so make listeners idempotent. Standalone
`ForkIdWatcher.start()` keeps the existing ID as its baseline. Use
`startIncludingCurrent()` to opt into the starter behavior.

This closes one missed notification window. JVM startup can still exceed
the host timeout. Use warm snapshots and keep the host acknowledgment gate
enabled for workloads that depend on it.

The reseeder handles DRBG, SHA1PRNG, NativePRNG, and other providers using the
per-algorithm rules in [`docs/fork-entropy-design.md`](../../docs/fork-entropy-design.md).
`SHA1PRNG` instances held by direct field reference are the one case that
needs a manual swap; see the core hook's README for the `freshSHA1PRNG()`
helper.

## Configuration

| Property | Default | Notes |
|---|---|---|
| `nanovm.fork-hook.enabled` | `true` | Set to `false` to disable the starter without removing it from the classpath. |
| `nanovm.fork-hook.path` | `/run/nanovm/fork_id` | Guest-agent fork-id path. `-Dnanovm.forkIdPath=...` wins over this. |
| `nanovm.fork-hook.poll-interval` | `50ms` | Watcher poll interval. Shorter = tighter post-fork window, one extra `stat(2)` per interval. |
| `nanovm.fork-hook.auto-register-secure-random-beans` | `true` | Scan the context for `SecureRandom` beans and register them with the reseeder. |

## Non-web applications

The watcher thread is a **daemon thread**. A Spring Boot application with
no non-daemon work (no embedded web server, no `@Scheduled` with a
non-daemon executor, no long-lived application code holding
`main`) exits ~0.2 s after `SpringApplication.run` returns — the starter
alone does not keep the JVM alive. This matters for:

- Batch / CLI style Spring Boot applications that `exit(0)` after `run`.
- Micronaut or Quarkus applications using the core library directly
  (same shape).

Keep the JVM alive by the usual means (an embedded web server, a
`@Scheduled` task with a non-daemon executor, or a user-thread `latch.await()`).
The entropy probe (`clients/java-fork-hook-entropy-probe`) depends on
`spring-boot-starter-web` for exactly this reason.

## Running outside a nanovm guest

If `/run/nanovm/fork_id` does not exist (local development, unit tests on a
developer laptop), the watcher runs harmlessly and never fires — the file is
simply never present, so no fork event is observed. The starter never errors
out on that case.

## Post-fork SecureRandom reseed window

The engine opens the fork's port-forward listeners as soon as
`/dev/urandom` and `/run/nanovm/fork_id` are fresh. The watcher
observes the file change asynchronously — by default every 50 ms —
and only then calls `SecureRandomReseeder`. Real-KVM measurement
on 2026-12-27 showed the reseed completing 150–300 ms after
`fork_id` updated.

That window matters if your application can serve an HTTP
request — or run a `@Scheduled` task, `CommandLineRunner`, or any
other startup hook — during those few hundred milliseconds **and**
derives a secret (session ID, JWT, pairing token, CSRF nonce) from
a `SecureRandom`. Picking a specific provider is **not** enough:

- `SHA1PRNG` and in-memory `DRBG` keep the parent's state until
  the reseeder runs. Two forks that both draw before the hook
  fires can emit the same token.
- `NativePRNG` (the JVM default on Linux) looks safe but is
  **not** inside this window. OpenJDK's `NativePRNG` keeps a
  `nextBuffer` of `/dev/urandom` bytes with a `MAX_BUFFER_TIME =
  100 ms` reuse horizon, and XORs that buffer with an internal
  SHA1PRNG `mixRandom` seeded once. A snapshot taken mid-buffer
  gives every fork the same buffered bytes and the same mixer,
  so the first `nextBytes()` call in two forks within ~100 ms of
  the parent's last call can return **identical** output. The
  reseeder's `setSeed()` call does fix NativePRNG's mixer, but
  only once it runs.

**Mitigations, strongest first:**

1. Register an application `ForkListener` that flips a readiness
   flag when it runs (your listener is invoked **after**
   `SecureRandomReseeder` has reseeded every registered
   `SecureRandom`). Have your request filter — and any
   scheduled task that mints secrets — wait on that flag for a
   bounded time (e.g. 500 ms) before admitting traffic or
   emitting outbound work. This is the one mitigation that
   covers both inbound HTTP and outbound jobs.
2. Shorten `nanovm.fork-hook.poll-interval` (e.g. `10ms`) if the
   extra `stat(2)` per poll is acceptable — closes most of the
   gap but does not eliminate it, and does not cover outbound
   work that races the listener.
3. Once the engine-side gate ships (below), the inbound HTTP
   half is handled for you; the listener-based readiness gate
   is still required for scheduled / startup-time work that
   doesn't come through the port.

The engine-side plan is to gate the host port-forward bind on a
guest-agent `FORK_HOOK_DONE` RPC so port proxies only bind after
the starter confirms the reseed, with a fail-closed timeout.
That change sits outside this starter; tracked in
`docs/threat-model.md` G4 and `docs/fork-entropy-design.md`.

## What this starter does not do

- It does not touch `java.util.Random` / `ThreadLocalRandom` — those are not
  cryptographic.
- It does not rotate application-managed secrets (JWT signing keys, session
  cookies cached from `/dev/urandom` at startup). Register an application
  `ForkListener` bean to handle those; the starter picks it up automatically.
- It is a Spring Boot starter only. Micronaut and Quarkus starters are
  deliberately out of scope for the first public release; the core library is
  framework-agnostic and can be wired by hand in either until a native starter
  ships.

## Build and test

```sh
cd clients/java-fork-hook-spring-boot-starter
mvn -B verify
```
