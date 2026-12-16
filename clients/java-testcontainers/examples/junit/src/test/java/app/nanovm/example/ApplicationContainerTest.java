package app.nanovm.example;

import static org.junit.jupiter.api.Assertions.assertEquals;

import app.nanovm.testcontainers.NanoVmContainer;
import app.nanovm.testcontainers.NanoVmWait;
import java.time.Duration;
import org.junit.jupiter.api.Test;
import org.testcontainers.junit.jupiter.Container;
import org.testcontainers.junit.jupiter.Testcontainers;

@Testcontainers
final class ApplicationContainerTest {
    @Container
    static final NanoVmContainer APPLICATION =
            NanoVmContainer.builder()
                    .controlPlaneUrl(requiredEnvironment("NANOVM_URL"))
                    .apiToken(requiredEnvironment("NANOVM_API_TOKEN"))
                    .snapshotId(Long.parseLong(requiredEnvironment("NANOVM_SNAPSHOT_ID")))
                    .withExposedPorts(8080)
                    .waitingFor(
                            NanoVmWait.forHttp("/ready")
                                    .forPort(8080)
                                    .withStartupTimeout(Duration.ofSeconds(15)))
                    .build();

    @Test
    void applicationIsReady() {
        var response =
                APPLICATION.getEndpoint(8080).request("GET", "/ready", null, null);
        assertEquals(200, response.statusCode());
    }

    private static String requiredEnvironment(String name) {
        String value = System.getenv(name);
        if (value == null || value.isBlank()) {
            throw new IllegalStateException(name + " must be set");
        }
        return value;
    }
}
