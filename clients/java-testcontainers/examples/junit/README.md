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
