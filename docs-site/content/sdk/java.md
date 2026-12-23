# Java SDK

`nanovm-java` is a Java 17 client for the NanoVM control-plane REST
API. The control plane does not expose a gRPC service; the SDK
follows the published OpenAPI and Rust route contract directly.

## Install

Maven:

```xml
<dependency>
  <groupId>app.nanovm</groupId>
  <artifactId>nanovm-java</artifactId>
  <version>0.0.3</version>
</dependency>
```

Gradle:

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

The bearer token is sent only to the configured base URI. It can also
be loaded from `NANOVM_API_TOKEN` with `apiTokenFromEnvironment()`.

## Operations

- VM: create, list, inspect, start, stop, destroy.
- Snapshots: create, fork, restore, delete.
- Guest: exec (blocking and streaming), file copy.
- Keys: list, create, revoke.

The complete API reference and publishing notes live in
[`clients/java/`](https://github.com/ip888/Rust-nano-vm/tree/main/clients/java).
