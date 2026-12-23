package app.nanovm.sdk;

import static org.junit.jupiter.api.Assertions.assertTrue;

import com.fasterxml.jackson.databind.JsonNode;
import java.nio.file.Path;
import org.junit.jupiter.api.Test;

final class OpenApiCompatibilityTest {
    @Test
    void publicLifecyclePathsRemainRepresentedInTheGeneratedContract() throws Exception {
        JsonNode spec =
                NanoVmClient.defaultObjectMapper()
                        .readTree(Path.of("../../docs/openapi.json").toFile());
        JsonNode paths = spec.path("paths");

        for (String path :
                new String[] {
                    "/v1/vms",
                    "/v1/vms/{id}",
                    "/v1/vms/{id}/start",
                    "/v1/vms/{id}/stop",
                    "/v1/vms/{id}/snapshot",
                    "/v1/snapshots",
                    "/v1/snapshots/{id}",
                    "/v1/snapshots/{id}/restore",
                    "/v1/snapshots/{id}/fork"
                }) {
            assertTrue(paths.has(path), "OpenAPI is missing SDK path " + path);
        }
        assertTrue(paths.has("/v1/vms/{id}/ports/{port}/{path}"));
        JsonNode createVm =
                spec.path("components").path("schemas").path("CreateVmRequest").path("properties");
        assertTrue(createVm.has("net_backend"));
        assertTrue(createVm.has("port_forwards"));
    }
}
