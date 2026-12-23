# Publishing the Java SDK

The authoritative version is `0.0.3` in [pom.xml](pom.xml), matching the
Gradle version and the Rust workspace. The Gradle `maven-publish` plugin emits
both Maven POM metadata and Gradle Module Metadata (`.module`).

## Dry run

From this directory:

```sh
mvn -B verify
mvn -B deploy -DaltDeploymentRepository=local::default::file:target/repository
gradle publishToMavenLocal
```

Inspect:

```sh
find target/repository/app/nanovm/nanovm-java -maxdepth 2 -type f
find "${HOME}/.m2/repository/app/nanovm/nanovm-java" -maxdepth 2 -type f
```

The Gradle publication must contain a `.module`, `.pom`, main JAR, source
JAR, and Javadoc JAR. Keep the generated names and coordinates identical
between Gradle and Maven.

## Maven Central

This repository does not contain signing keys or repository credentials.
Release maintainers must:

1. Bump the Java, Gradle, and Rust workspace versions together.
2. Run the dry run above on a clean checkout.
3. Configure the Maven Central publishing environment with an approved
   publisher account and an ephemeral GPG signing key.
4. Publish the `app.nanovm:nanovm-java` publication through the approved Maven
   Central Portal workflow.
5. Verify the POM, source JAR, Javadoc JAR, signatures, Gradle module
   metadata, and Java 17 compatibility before announcing the release.

Credentials and private signing material must never be committed to this
repository or stored in workflow logs.
