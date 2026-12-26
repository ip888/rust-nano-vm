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
