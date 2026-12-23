# NanoVM Testcontainers driver

Java 17 integration for JUnit suites that already use Testcontainers lifecycle
annotations. `NanoVmContainer` implements Testcontainers' `Startable`, so
`@Container` owns start/stop/close behavior without requiring a Docker daemon.
The driver uses the public Java SDK and control-plane REST API; it does not
invent an OCI, image-pull, database, JDK-vendor, or framework-specific layer.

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

The control plane must already be reachable and configured with an application
image. An "image" here is NanoVM configuration (kernel/rootfs or server defaults)
or an already warmed snapshot; it is not an OCI image name.

## Fork a pre-warmed snapshot

```java
@Testcontainers
class ApplicationTest {
    @Container
    static final NanoVmContainer APPLICATION =
            NanoVmContainer.builder()
                    .controlPlaneUrl(System.getenv("NANOVM_URL"))
                    .apiToken(System.getenv("NANOVM_API_TOKEN"))
                    .snapshotId(Long.parseLong(System.getenv("NANOVM_SNAPSHOT_ID")))
                    .withExposedPorts(8080)
                    .waitingFor(
                            NanoVmWait.forHttp("/actuator/health")
                                    .forPort(8080)
                                    .withStartupTimeout(Duration.ofSeconds(10)))
                    .build();

    @Test
    void servesRequests() {
        var response =
                APPLICATION.getEndpoint(8080)
                        .request("GET", "/api/hello", null, null);
        assertEquals(200, response.statusCode());
    }
}
```

`snapshotId` is caller-owned. Starting forks it; stopping destroys the fork,
while closing the container leaves the snapshot intact.

## Warm once, then fork

Omit `snapshotId` and supply a wait strategy. `start()` creates and starts the
cold seed, runs the readiness check, snapshots the warmed VM, destroys the seed,
and forks the snapshot. Testcontainers calls `stop()` for `@Container` cleanup;
that deletes the generated snapshot as well as the fork. A later `start()` warms
again. Calling `close()` directly performs the same terminal cleanup and marks
the container closed.

```java
NanoVmContainer.builder()
        .controlPlaneUrl("http://127.0.0.1:8080")
        .apiToken(token)
        .coldStartRequest(CreateVmRequest.builder()
                .vcpus(2)
                .memoryMib(2048)
                .netBackend(NetBackend.SMOLTCP)
                .build())
        .withExposedPorts(8080)
        .waitingFor(NanoVmWait.forHttp("/health").forPort(8080))
        .build();
```

The readiness request is sent through `/v1/vms/{id}/ports/{guestPort}` with the
SDK bearer token. The server only advertises the loopback `hostAddress` and
`hostPort` for operators; `NanoVmEndpoint.hostUri(...)` is local metadata, not
a promise that the listener is reachable by a remote test process. Use
`NanoVmEndpoint.request(...)` or `proxyUri(...)` in applications.

## Compatibility

| Testcontainers behavior | NanoVM driver |
| --- | --- |
| `Startable`, `@Container`, start/stop/close | Supported |
| Exposed guest port and mapped host metadata | Supported |
| Authenticated HTTP endpoint and proxy URI | Supported |
| HTTP and guest-exec readiness | Supported (`NanoVmWait`) |
| Guest exec | Supported where the backend exposes guest exec |
| File-to-guest and guest-to-host copy | Supported for individual files where the backend exposes guest exec |
| Docker console logs/log-message waits/follow output | Not available: the control plane has no log endpoint |
| Docker environment, command, bind mount, network, link, image, volume APIs | Unsupported by the REST contract |
| Directory copy | Unsupported; stage files individually |
| Database/JDBC convenience modules | No driver-specific behavior; application tests remain DB-agnostic |

Unsupported Docker-only operations fail explicitly rather than falling through
to a Docker client. Resource cleanup is best-effort and reports cleanup failures
as suppressed exceptions so the original startup failure is retained.

The current KVM snapshot implementation cannot carry a vsock device through a
snapshot. Guest exec (and therefore file copy, because that API shares the
vsock transport) is available on cold/running backends that support vsock, but
not on current KVM snapshot forks. HTTP endpoint readiness and requests remain
available through port forwards; choose those operations for KVM-forked tests.

## Build and test

From the repository root, install the sibling SDK locally first:

```sh
(cd clients/java && mvn -B install)
(cd clients/java-testcontainers && mvn -B verify)
(cd clients/java-testcontainers && gradle --no-daemon test)
```

See [examples/junit](examples/junit) for a reproducible JUnit project.
