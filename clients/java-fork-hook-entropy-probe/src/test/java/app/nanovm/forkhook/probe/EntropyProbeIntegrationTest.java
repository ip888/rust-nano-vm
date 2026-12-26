/* SPDX-License-Identifier: Apache-2.0 OR MIT */
package app.nanovm.forkhook.probe;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.ByteArrayOutputStream;
import java.io.PrintStream;
import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.UUID;
import java.util.regex.Matcher;
import java.util.regex.Pattern;
import app.nanovm.forkhook.ForkIdWatcher;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.boot.test.web.server.LocalServerPort;
import org.springframework.test.context.TestPropertySource;

/**
 * End-to-end integration test for the probe — does <strong>not</strong> use KVM. Boots the real
 * Spring Boot application on a random port, asserts that {@code /actuator/health} reports {@code
 * UP} (so {@code warmup.sh} would succeed against it), captures stdout, writes a fresh
 * {@code fork_id} file, and asserts that the two {@code tag=fork=...} lines appear with the new
 * id. Catches the failure mode the 2026-12-26 laptop run surfaced: without
 * {@code spring-boot-starter-web}, the JVM exits before any fork can be observed.
 */
@SpringBootTest(webEnvironment = SpringBootTest.WebEnvironment.RANDOM_PORT)
@TestPropertySource(
        properties = {
            "nanovm.fork-hook.poll-interval=20ms",
            "nanovm.fork-hook.path=" + EntropyProbeIntegrationTest.FORK_ID_FILE
        })
class EntropyProbeIntegrationTest {

    static final String FORK_ID_FILE = "/tmp/nanovm-probe-it-fork_id";

    private static final Pattern LINE =
            Pattern.compile(
                    "NANOVM_ENTROPY_PROBE tag=(\\S+) provider=(\\S+) hex=([0-9a-fA-F]{64})");

    @LocalServerPort int port;
    @Autowired ForkIdWatcher watcher;

    @Test
    void probeStaysUpServesActuatorAndEmitsForkLinesOnForkIdChange() throws Exception {
        // 1. Spring is up because this test runs; actuator health is 200.
        var http = HttpClient.newHttpClient();
        var health =
                http.send(
                        HttpRequest.newBuilder(
                                        URI.create(
                                                "http://127.0.0.1:" + port + "/actuator/health"))
                                .timeout(Duration.ofSeconds(5))
                                .build(),
                        HttpResponse.BodyHandlers.ofString());
        assertEquals(200, health.statusCode());
        assertTrue(health.body().contains("\"status\":\"UP\""), "actuator/health body: " + health.body());

        // 2. Catch-all route returns 200 — warmup.sh hits /vets /owners etc.
        var vets =
                http.send(
                        HttpRequest.newBuilder(URI.create("http://127.0.0.1:" + port + "/vets"))
                                .timeout(Duration.ofSeconds(5))
                                .build(),
                        HttpResponse.BodyHandlers.discarding());
        assertEquals(200, vets.statusCode());

        // 3. Trigger a fork event by writing a fresh id and let the watcher pick it up. Capture
        //    the hex lines from stdout. Spring Boot Tomcat suppresses System.out redirection
        //    because logging routes through logback, but the probe writes directly to
        //    System.out — so a tee here is sufficient.
        Path forkId = Path.of(FORK_ID_FILE);
        Files.deleteIfExists(forkId);
        var tee = new ByteArrayOutputStream();
        var original = System.out;
        System.setOut(new PrintStream(new TeeOutputStream(original, tee), true, StandardCharsets.UTF_8));
        try {
            // Give the watcher a poll cycle to observe absence before we write.
            Thread.sleep(80);
            String forkUuid = UUID.randomUUID().toString();
            Files.writeString(forkId, forkUuid);
            // Poll the watcher itself first, so a failure to detect the write
            // produces a clearer error than "stdout did not include our hex".
            long watcherDeadline = System.nanoTime() + Duration.ofSeconds(2).toNanos();
            while (System.nanoTime() < watcherDeadline
                    && !forkUuid.equals(watcher.currentForkId())) {
                Thread.sleep(25);
            }
            assertEquals(forkUuid, watcher.currentForkId(), "watcher must observe the fork id");
            List<Matcher> matches = awaitTagForkLines(tee, forkUuid, Duration.ofSeconds(5));
            assertEquals(
                    2,
                    matches.size(),
                    "expected both default and sha1prng fork lines; got: " + tee);
            String defaultHex = findProvider(matches, "default");
            String sha1Hex = findProvider(matches, "sha1prng");
            assertNotNull(defaultHex, "missing default fork line");
            assertNotNull(sha1Hex, "missing sha1prng fork line");
            assertNotEquals(defaultHex, sha1Hex, "two providers should disagree on random bytes");
        } finally {
            System.setOut(original);
            Files.deleteIfExists(forkId);
        }
    }

    private static List<Matcher> awaitTagForkLines(
            ByteArrayOutputStream tee, String forkUuid, Duration timeout) throws Exception {
        long deadline = System.nanoTime() + timeout.toNanos();
        while (System.nanoTime() < deadline) {
            String out = tee.toString(StandardCharsets.UTF_8);
            Matcher m = LINE.matcher(out);
            List<Matcher> hits = new ArrayList<>();
            while (m.find()) {
                if (m.group(1).equals("fork=" + forkUuid)) {
                    hits.add(m.toMatchResult() instanceof Matcher mm ? mm : null);
                }
            }
            // Cheaper: re-run matcher collecting MatchResult directly.
            hits.clear();
            Matcher scan = LINE.matcher(out);
            while (scan.find()) {
                if (scan.group(1).equals("fork=" + forkUuid)) {
                    hits.add(cloneMatcher(scan, out));
                }
            }
            if (hits.size() >= 2) {
                return hits;
            }
            Thread.sleep(50);
        }
        throw new AssertionError(
                "timed out waiting for two fork lines with id " + forkUuid + ", got: " + tee);
    }

    private static Matcher cloneMatcher(Matcher scan, String out) {
        Matcher m = LINE.matcher(out);
        m.region(scan.start(), out.length());
        if (!m.find()) {
            throw new IllegalStateException("match disappeared on re-scan");
        }
        return m;
    }

    private static String findProvider(List<Matcher> matches, String provider) {
        for (Matcher m : matches) {
            if (provider.equals(m.group(2))) {
                return m.group(3);
            }
        }
        return null;
    }

    private static final class TeeOutputStream extends java.io.OutputStream {
        private final java.io.OutputStream a;
        private final java.io.OutputStream b;

        TeeOutputStream(java.io.OutputStream a, java.io.OutputStream b) {
            this.a = a;
            this.b = b;
        }

        @Override
        public void write(int b) throws java.io.IOException {
            a.write(b);
            this.b.write(b);
        }

        @Override
        public void write(byte[] buf, int off, int len) throws java.io.IOException {
            a.write(buf, off, len);
            b.write(buf, off, len);
        }

        @Override
        public void flush() throws java.io.IOException {
            a.flush();
            b.flush();
        }
    }
}
