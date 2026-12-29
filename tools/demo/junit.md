# A private KVM fleet for JUnit 5

Run this example on a trusted Linux x86-64 KVM host with JDK 21, Maven
and Python 3.11+. It needs the Java SDK and Testcontainers driver with
template support, the `CatalogueKvmIT` example and the control plane with
verified initramfs templates. Check these are present in the same checkout.

Start from the [catalogue build instructions](README.md). Keep the Python
archive in `$work/python.cpio.gz`. After packaging the guest, the test
needs neither a Docker daemon nor an existing server. For a locally built
stack, use these commands at the repository root:

```sh
set -eu
mvn -B -f clients/java/pom.xml install
mvn -B -f clients/java-testcontainers/pom.xml install
mvn -B -f clients/java-testcontainers/examples/junit/pom.xml test-compile
python3 -B tools/demo/junit.py "$work/junit" \
  --kernel tools/kernel/cache/bzImage-jvm --archive "$work/python.cpio.gz" \
  --server target/release/nanovm-control-plane \
  --worker target/release/nanovm-vmm-child --jailer target/release/nanovm-jailer
```

Use a fresh output directory on each run. The driver and SDK installs
populate the local Maven cache. The example test runs offline with the
same cache, so keep the Maven executable on PATH and use MAVEN_OPTS
consistently if overriding the cache location. With verified Linux
binaries, use their matching worker and jailer paths above and include
`guest/nanovm-agent` when building the archive.

The runner starts a private loopback server with a temporary test credential
in the child environment. The first container warms a Python VM, snapshots
it and replaces it with a fork. A second container borrows the same
snapshot. JUnit verifies two live copies with distinct IDs and independent
counters. The runner requires a fresh passing Surefire report, zero
skipped tests and empty VM and snapshot inventories before fallback
cleanup. It fails if the server leaves files in its IPC or snapshot
directories or the host OOM count grows. Keep trial logs and Maven reports
private. A passing test measures correctness for this fixture.

## Self-hosted GitHub Actions example

For a trusted, dedicated runner with the tools above, provision the
verified JVM kernel and Python archive under `/opt/nanovm-fixtures`.
Use isolated runners for trusted revisions only. The following example
is opt-in. It has no pull request trigger, publishing step or stored API
token.

```yaml
name: KVM catalogue acceptance
on: workflow_dispatch
permissions:
  contents: read
jobs:
  catalogue:
    runs-on: [self-hosted, linux, x64, kvm]
    timeout-minutes: 30
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1
        with:
          persist-credentials: false
      - name: Build runtime and Java client
        run: |
          cargo build --locked --release -p control-plane -p nanovm-jailer --bins
          cargo build --locked --release -p nanovm-vmm-child --features production
          mvn -B -f clients/java/pom.xml install
          mvn -B -f clients/java-testcontainers/pom.xml install
          mvn -B -f clients/java-testcontainers/examples/junit/pom.xml test-compile
      - name: Verify two live forks
        run: |
          work=$(mktemp -d /var/tmp/nvm.XXXXXXXX)
          python3 -B tools/demo/junit.py "$work/junit" \
            --kernel /opt/nanovm-fixtures/bzImage-jvm \
            --archive /opt/nanovm-fixtures/python.cpio.gz \
            --server target/release/nanovm-control-plane \
            --worker target/release/nanovm-vmm-child \
            --jailer target/release/nanovm-jailer
```
