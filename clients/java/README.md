# NanoVM Java SDK

Java 17 client for the NanoVM control-plane **REST** API. The control plane
does not currently expose a gRPC service; the SDK intentionally follows its
published OpenAPI and Rust route contract instead of defining an unsupported
server protocol.

## Install

Maven:

```xml
<dependency>
  <groupId>app.nanovm</groupId>
  <artifactId>nanovm-java</artifactId>
  <version>0.0.3</version>
</dependency>
```

Gradle (Kotlin or Groovy DSL):

```kotlin
implementation("app.nanovm:nanovm-java:0.0.3")
```

## Use

```java
try (var client = NanoVmClient.builder("http://127.0.0.1:8080")
        .apiToken(System.getenv("NANOVM_API_TOKEN"))
        .requestTimeout(Duration.ofSeconds(45))
        .build();
     var vm = client.vm(client.createVm(CreateVmRequest.builder()
        .vcpus(2)
        .memoryMib(2048)
        .netBackend(NetBackend.SMOLTCP)
        .portForwards(List.of(PortForward.loopback(8080, 0)))
        .build()))) {
    vm.start();
    var snap = vm.snapshot();
    var fork = client.forkSnapshot(snap.id());
}
```

The bearer token is sent only to the configured base URI. A token may also be
loaded explicitly from `NANOVM_API_TOKEN` with `apiTokenFromEnvironment()`.

## Operations

- VM create, list, inspect, start, stop, destroy
- VM snapshot, snapshot list, restore, fork, and delete
- Guest exec and file read/write
- Authenticated proxy requests to forwarded guest HTTP endpoints
- Runtime API-key issue, list, and revoke
- Structured health and transport/API errors
- Sync operations plus cancellable `CompletableFuture` variants
- `VmResource` and `SnapshotResource` for try-with-resources cleanup

Endpoint requests use the control-plane's
`/v1/vms/{id}/ports/{guestPort}` proxy. `VmEndpoint.hostAddress` and
`hostPort` are server metadata, not a requirement to expose the loopback port
to clients.

## Errors, timeout, and cancellation

Non-2xx responses throw `NanoVmException` with the HTTP status, stable server
`code`, message, and optional `Retry-After`. Malformed responses, transport
failures, and timeouts have status `0`.

Async methods return a `CompletableFuture`; cancel it to cancel the request.
Closing the client cancels outstanding futures. Sync methods use the configured
request timeout. Forward-compatible response decoding maps unknown states to
`VmState.UNKNOWN` and ignores unknown JSON fields.

## Build and test

```sh
cd clients/java
mvn -B verify
# or
gradle test
```

See [PUBLISHING.md](PUBLISHING.md) for release and local publication checks.
