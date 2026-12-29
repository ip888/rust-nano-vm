package app.nanovm.example;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import app.nanovm.sdk.CreateVmRequest;
import app.nanovm.sdk.NanoVmClient;
import app.nanovm.testcontainers.NanoVmContainer;
import app.nanovm.testcontainers.NanoVmWait;
import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.time.Instant;
import org.junit.jupiter.api.Test;
import org.testcontainers.junit.jupiter.Container;
import org.testcontainers.junit.jupiter.Testcontainers;

/** Explicit opt-in integration test for a private Python catalogue template on a KVM fleet. */
@Testcontainers
final class CatalogueKvmIT {
    private static final ObjectMapper JSON = new ObjectMapper();

    @Container
    static final NanoVmContainer FIRST =
            builder().coldStartRequest(
                            CreateVmRequest.builder().template("python").memoryMib(384).build())
                    .build();

    private static NanoVmContainer.Builder builder() {
        return NanoVmContainer.builder()
                .controlPlaneUrl(required("NANOVM_URL"))
                .apiToken(required("NANOVM_API_TOKEN"))
                .withExposedPorts(8080)
                .requestTimeout(Duration.ofSeconds(60))
                .waitingFor(CatalogueKvmIT::ready);
    }

    private static String required(String name) {
        String value = System.getenv(name);
        if (value == null || value.isBlank()) {
            throw new IllegalStateException("missing " + name);
        }
        return value;
    }

    private static void ready(NanoVmContainer vm) {
        // Throw runtime exceptions during startup so the driver can release partial resources.
        if (!"fleet".equals(vm.getControlPlaneHealth().backend())) {
            throw new IllegalStateException("expected the private fleet backend");
        }
        NanoVmWait.forExec("/nanovm/busybox", "true")
                .withStartupTimeout(Duration.ofSeconds(30))
                .waitUntilReady(vm);
        var clock = vm.execInContainer("/nanovm/clock", Long.toString(Instant.now().getEpochSecond()));
        if (!Integer.valueOf(0).equals(clock.exitCode())
                || Math.abs(Long.parseLong(clock.stdout().trim()) - Instant.now().getEpochSecond()) > 2) {
            throw new IllegalStateException("failed to synchronize the guest clock");
        }
        NanoVmWait.forHttp("/")
                .forPort(8080)
                .withStartupTimeout(Duration.ofSeconds(45))
                .waitUntilReady(vm);
    }

    private static JsonNode catalogue(NanoVmContainer vm) throws IOException {
        var response = vm.getEndpoint(8080).request("GET", "/", null, null);
        assertEquals(200, response.statusCode());
        JsonNode data = JSON.readTree(response.body());
        assertEquals("python", data.path("app").asText());
        assertEquals(300000, data.path("rows_in_memory").asInt());
        assertEquals("product-0", data.path("cheapest").asText());
        return data;
    }

    private static String identity(NanoVmContainer vm) {
        var id = new String(vm.copyFileFromContainer("/run/nanovm/fork_id"), StandardCharsets.UTF_8).trim();
        assertFalse(id.isEmpty());
        return id;
    }

    @Test
    void twoLiveForksInheritStateAndAdvanceIndependently() throws Exception {
        assertTrue(FIRST.isRunning());
        long snapshot = FIRST.getSnapshotId();
        try (NanoVmContainer second = builder().snapshotId(snapshot).build()) {
            second.start();
            assertTrue(second.isRunning());
            assertNotEquals(FIRST.getVmId(), second.getVmId());
            assertNotEquals(identity(FIRST), identity(second));
            // One seed readiness GET, one restored readiness GET, then this request.
            var a = catalogue(FIRST);
            var b = catalogue(second);
            assertEquals(3, a.path("requests_served").asInt());
            assertEquals(3, b.path("requests_served").asInt());
            assertNotEquals(a.path("token"), b.path("token"));
            assertEquals(4, catalogue(second).path("requests_served").asInt());
            assertEquals(5, catalogue(second).path("requests_served").asInt());
            assertEquals(4, catalogue(FIRST).path("requests_served").asInt());
        }
        // The borrowed snapshot remains available to its owner.
        try (var client = NanoVmClient.builder(required("NANOVM_URL"))
                .apiTokenFromEnvironment().build()) {
            assertTrue(client.listSnapshots().snapshots().stream().anyMatch(s -> s.id() == snapshot));
            assertEquals(1, client.listVms().vms().size());
        }
        assertEquals(5, catalogue(FIRST).path("requests_served").asInt());
    }
}
