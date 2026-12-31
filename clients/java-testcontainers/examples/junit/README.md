# JUnit example

Install the SDK and driver, then run with a reachable control plane and a
previously warmed snapshot:

```sh
(cd clients/java && mvn -B install)
(cd clients/java-testcontainers && mvn -B install)
cd clients/java-testcontainers/examples/junit
NANOVM_URL=http://127.0.0.1:8080 \
NANOVM_API_TOKEN=token \
NANOVM_SNAPSHOT_ID=42 \
mvn -B test
```

The application at guest port 8080 must expose `GET /ready` with HTTP 200. The
snapshot and application remain framework-independent.

## Warm a named template and verify two live copies

`CatalogueKvmIT` is an opt-in test. Use a private, initially empty KVM
fleet running the initramfs template API with the reference Python catalogue
registered as `python`. It needs a trusted guest with `/nanovm/clock`, the
catalogue service on port 8080 and the NanoVM agent. The URL and token
must belong to that private test server. The driver needs VM creation,
guest exec and file reads, HTTP proxying, snapshots, forks and cleanup.
Keep the token out of command histories and logs.

From the repository root, with `NANOVM_URL` and `NANOVM_API_TOKEN` set:

```sh
mvn -B -f clients/java/pom.xml install
mvn -B -f clients/java-testcontainers/pom.xml install
mvn -B -f clients/java-testcontainers/examples/junit/pom.xml -Dtest=CatalogueKvmIT test
```

The JUnit extension owns the first container. Starting it boots a 384 MiB
seed by template name, synchronizes its clock, waits for a successful
GET, takes a snapshot, deletes the seed and boots the first fork. A
second container borrows that snapshot. Both must return the same
inherited request count and distinct guest identities. After independent
writes, closing the second container must leave the first and the
snapshot available. JUnit teardown removes the first and the snapshot.
Check the server's VM and snapshot inventories after the test exits.
This test runs a Java client against the Python guest. The Petclinic
restore test separately verifies the JVM fork hook.
