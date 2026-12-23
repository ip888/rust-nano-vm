# Testcontainers driver

`nanovm-testcontainers` is a Java 17 integration for JUnit suites that
already use Testcontainers lifecycle annotations. `NanoVmContainer`
implements Testcontainers' `Startable`, so `@Container` owns
start/stop/close behavior **without requiring a Docker daemon**. The
driver uses the public Java SDK and control-plane REST API; it does
not invent an OCI, image-pull, database, JDK-vendor, or
framework-specific layer.

## Install

Maven:

```xml
<dependency>
  <groupId>app.nanovm</groupId>
  <artifactId>nanovm-testcontainers</artifactId>
  <version>0.0.3</version>
  <scope>test</scope>
</dependency>
```

Gradle:

```kotlin
testImplementation("app.nanovm:nanovm-testcontainers:0.0.3")
testImplementation("org.testcontainers:junit-jupiter:1.21.3")
```

A control plane must already be reachable and configured with an
application image. An "image" here is NanoVM configuration
(kernel/rootfs or server defaults), or an already-warmed snapshot; it
is not an OCI image name.

The control plane refuses to start without `NANOVM_API_TOKENS` by
default (or an explicit `NANOVM_ALLOW_ANONYMOUS=1` for local dev);
pass the bearer token to the builder:

```java
NanoVmContainer.builder()
    .controlPlane(URI.create("http://127.0.0.1:8080"))
    .apiToken(System.getenv("NANOVM_API_TOKEN"))
    .snapshotId("snap-01J…")
    .build();
```

## Fork a pre-warmed snapshot

```java
@Testcontainers
class ApplicationTest {
    @Container
    static final NanoVmContainer APPLICATION =
            NanoVmContainer.builder()
                    .controlPlane(URI.create("http://127.0.0.1:8080"))
                    .snapshotId("snap-01J…")
                    .build();

    @Test
    void health() {
        var port = APPLICATION.mappedPort(8080);
        // Standard HTTP client calls into the forked JVM.
    }
}
```

Each `@Container` instance restores from the shared snapshot in
milliseconds instead of re-running the cold boot per test class.

## Where to go next

- [`clients/java-testcontainers/examples/junit/`](https://github.com/ip888/Rust-nano-vm/tree/main/clients/java-testcontainers/examples/junit)
  — a complete JUnit 5 sample.
- [Benchmarking](../benchmarking.md) — the per-fork cost measured on
  real workloads.
