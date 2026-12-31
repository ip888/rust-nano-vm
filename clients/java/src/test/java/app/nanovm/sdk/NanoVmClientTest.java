package app.nanovm.sdk;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.fasterxml.jackson.databind.JsonNode;
import com.sun.net.httpserver.HttpExchange;
import com.sun.net.httpserver.HttpServer;
import java.io.IOException;
import java.net.InetSocketAddress;
import java.net.URI;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;

final class NanoVmClientTest {
    private HttpServer server;
    private final List<NanoVmClient> clients = new ArrayList<>();

    @AfterEach
    void tearDown() {
        clients.forEach(NanoVmClient::close);
        if (server != null) {
            server.stop(0);
        }
    }

    @Test
    void serializesTemplateAndRetainsLegacyConstructor() throws Exception {
        var mapper = new com.fasterxml.jackson.databind.ObjectMapper();
        var legacy = new CreateVmRequest(null, null, null, null, null, null, null, null, null);
        assertEquals("{}", mapper.writeValueAsString(legacy));
        var template = CreateVmRequest.builder().template("python").build();
        assertEquals("{\"template\":\"python\"}", mapper.writeValueAsString(template));
        assertThrows(
                IllegalArgumentException.class,
                () -> CreateVmRequest.builder().template(" ").build());
    }

    @Test
    void exercisesVmSnapshotForkAndEndpointLifecycle() throws Exception {
        List<String> requests = new ArrayList<>();
        server =
                server(
                        exchange -> {
                            String request =
                                    exchange.getRequestMethod() + " " + exchange.getRequestURI();
                            requests.add(request);
                            assertEquals(
                                    "Bearer secret",
                                    exchange.getRequestHeaders().getFirst("Authorization"));
                            switch (request) {
                                case "POST /v1/vms" ->
                                        respond(
                                                exchange,
                                                201,
                                                """
                        {"id":7,"display":"vm-0000000000000007","state":"running",
                         "endpoints":[{"guest_port":8080,"host_address":"127.0.0.1","host_port":4567}]}
                        """);
                                case "POST /v1/vms/7/snapshot" ->
                                        respond(
                                                exchange,
                                                201,
                                                """
                        {"id":9,"display":"snapshot-0000000000000009","dir":"/snapshots/9"}
                        """);
                                case "POST /v1/snapshots/9/fork" ->
                                        respond(
                                                exchange,
                                                201,
                                                """
                        {"vm":{"id":8,"display":"vm-0000000000000008","state":"running","endpoints":[]},
                         "fork_ms":3,"fork_count":1,"fork_total_ms":3}
                        """);
                                case "GET /v1/vms/7/ports/8080", "GET /v1/vms/7/ports/8080?q=1" ->
                                        respond(exchange, 200, "ok");
                                case "POST /v1/vms/7/ports/8080/hello?x=1" -> {
                                    assertEquals("endpoint-body", body(exchange));
                                    respond(exchange, 201, "{\"ok\":true}");
                                }
                                case "DELETE /v1/vms/8", "DELETE /v1/snapshots/9" ->
                                        exchange.sendResponseHeaders(204, -1);
                                default ->
                                        respond(
                                                exchange,
                                                500,
                                                "{\"error\":{\"code\":\"test\",\"message\":\""
                                                        + request.replace("\"", "")
                                                        + "\"}}");
                            }
                        });
        NanoVmClient client = client();

        VmHandle vm =
                client.createVm(
                        CreateVmRequest.builder()
                                .vcpus(2)
                                .memoryMib(1024)
                                .netBackend(NetBackend.SMOLTCP)
                                .portForwards(List.of(PortForward.loopback(8080, 4567)))
                                .build());
        assertEquals(VmState.RUNNING, vm.state());
        assertEquals(8080, vm.endpoint(8080).guestPort());
        for (String root : List.of("/", "", "/?q=1", "?q=1")) {
            assertEquals(
                    200,
                    client.endpoint(vm.id(), 8080).request("GET", root, null, null).statusCode());
        }

        Snapshot snapshot = client.snapshotVm(vm.id(), "/snapshots/9");
        ForkResult fork = client.forkSnapshot(snapshot.id());
        assertEquals(3, fork.forkMs());

        HttpResponse<byte[]> endpoint =
                client.endpoint(vm.id(), 8080)
                        .request(
                                "POST",
                                "/hello?x=1",
                                "endpoint-body".getBytes(StandardCharsets.UTF_8),
                                Map.of("Content-Type", "text/plain"));
        assertEquals(201, endpoint.statusCode());
        assertEquals("{\"ok\":true}", new String(endpoint.body(), StandardCharsets.UTF_8));

        try (VmResource forkResource = client.vm(fork.vm());
                SnapshotResource snapshotResource = client.snapshot(snapshot.id())) {
            assertEquals(8, forkResource.id());
        }
        assertTrue(requests.contains("DELETE /v1/vms/8"));
        assertTrue(requests.contains("DELETE /v1/snapshots/9"));
    }

    @Test
    void returnsTypedApiErrorsAndRetryAdvice() throws Exception {
        server =
                server(
                        exchange -> {
                            exchange.getResponseHeaders().add("Retry-After", "4");
                            respond(
                                    exchange,
                                    429,
                                    """
                    {"error":{"code":"fork_quota_exceeded","message":"slow down"}}
                    """);
                        });

        NanoVmException error = assertThrows(NanoVmException.class, () -> client().forkSnapshot(9));
        assertEquals(429, error.statusCode());
        assertEquals("fork_quota_exceeded", error.code());
        assertEquals(Duration.ofSeconds(4), error.retryAfter().orElseThrow());
    }

    @Test
    void cancellationAndClientCloseCancelInFlightRequests() throws Exception {
        CountDownLatch entered = new CountDownLatch(1);
        server =
                server(
                        exchange -> {
                            entered.countDown();
                            try {
                                Thread.sleep(500);
                            } catch (InterruptedException ignored) {
                                Thread.currentThread().interrupt();
                            }
                            respond(
                                    exchange,
                                    200,
                                    "{\"id\":1,\"display\":\"vm-1\",\"state\":\"created\"}");
                        });
        NanoVmClient client = client(Duration.ofSeconds(5));
        CompletableFuture<byte[]> future = client.readFileAsync(1, "/tmp/file");
        assertTrue(entered.await(2, TimeUnit.SECONDS));
        assertTrue(future.cancel(true));

        CompletableFuture<VmStatus> closedFuture = client.getVmAsync(1);
        client.close();
        assertTrue(closedFuture.isCancelled());
    }

    @Test
    void reportsRequestTimeoutsAsTransportErrors() throws Exception {
        server =
                server(
                        exchange -> {
                            try {
                                Thread.sleep(250);
                            } catch (InterruptedException ignored) {
                                Thread.currentThread().interrupt();
                            }
                            respond(
                                    exchange,
                                    200,
                                    "{\"id\":1,\"display\":\"vm-1\",\"state\":\"created\"}");
                        });
        NanoVmClient client = client(Duration.ofMillis(50));

        NanoVmException error = assertThrows(NanoVmException.class, () -> client.getVm(1));
        assertTrue(error.isTransportError());
        assertTrue(error.getMessage().contains("timed out"));

        var completion =
                assertThrows(
                        java.util.concurrent.CompletionException.class,
                        () -> client(Duration.ofMillis(50)).getVmAsync(1).join());
        assertTrue(completion.getCause() instanceof NanoVmException);
        assertTrue(((NanoVmException) completion.getCause()).isTransportError());
    }

    @Test
    void supportsForwardCompatibleWireSerialization() throws Exception {
        String json =
                """
                {"id":42,"display":"vm-future","state":"draining",
                 "endpoints":[],"future_metadata":{"enabled":true}}
                """;

        VmHandle handle = NanoVmClient.defaultObjectMapper().readValue(json, VmHandle.class);
        assertEquals(VmState.UNKNOWN, handle.state());
        JsonNode serialized = NanoVmClient.defaultObjectMapper().valueToTree(handle);
        assertArrayEquals(
                new String[] {"display", "endpoints", "id", "state"}, sortedFieldNames(serialized));
    }

    @Test
    void managesRuntimeApiKeys() throws Exception {
        List<String> requests = new ArrayList<>();
        server =
                server(
                        exchange -> {
                            requests.add(
                                    exchange.getRequestMethod() + " " + exchange.getRequestURI());
                            switch (exchange.getRequestURI().getPath()) {
                                case "/v1/keys" -> {
                                    if (exchange.getRequestMethod().equals("POST")) {
                                        respond(
                                                exchange,
                                                201,
                                                """
                                                {"token":"nv_secret","id":"nvk_1","org":"default",
                                                 "created_at":"2026-12-01T00:00:00Z"}
                                                """);
                                    } else {
                                        respond(
                                                exchange,
                                                200,
                                                """
                                                {"keys":[{"id":"nvk_1","org":"default",
                                                 "created_at":"2026-12-01T00:00:00Z"}]}
                                                """);
                                    }
                                }
                                case "/v1/keys/nvk_1" -> exchange.sendResponseHeaders(204, -1);
                                default -> respond(exchange, 404, "{}");
                            }
                        });
        NanoVmClient client = client();

        assertEquals("nv_secret", client.issueApiKey().token());
        assertEquals("nvk_1", client.listApiKeys().keys().get(0).id());
        client.revokeApiKey("nvk_1");
        assertEquals(List.of("POST /v1/keys", "GET /v1/keys", "DELETE /v1/keys/nvk_1"), requests);
    }

    @Test
    void serializesFileContentAndExecRequestsUsingTheServerShape() throws Exception {
        AtomicInteger calls = new AtomicInteger();
        server =
                server(
                        exchange -> {
                            int call = calls.incrementAndGet();
                            String body = body(exchange);
                            if (call == 1) {
                                assertEquals(
                                        "{\"path\":\"/tmp/a\",\"content\":[0,1,255],\"mode\":420}",
                                        body);
                                respond(exchange, 200, "{\"bytes\":3}");
                            } else {
                                assertTrue(body.contains("\"program\":\"/bin/echo\""));
                                respond(
                                        exchange,
                                        200,
                                        "{\"exit_code\":0,\"stdout\":\"hello\\n\",\"stderr\":\"\","
                                                + "\"duration_ms\":1}");
                            }
                        });
        NanoVmClient client = client();

        assertEquals(3, client.writeFile(1, "/tmp/a", new byte[] {0, 1, -1}, 0644));
        ExecResult result = client.exec(1, ExecRequest.of("/bin/echo", "hello"));
        assertEquals(0, result.exitCode());
        assertEquals("hello\n", result.stdout());
    }

    private NanoVmClient client() {
        return client(Duration.ofSeconds(2));
    }

    private NanoVmClient client(Duration timeout) {
        NanoVmClient client =
                NanoVmClient.builder(
                                URI.create("http://127.0.0.1:" + server.getAddress().getPort()))
                        .apiToken("secret")
                        .requestTimeout(timeout)
                        .build();
        clients.add(client);
        return client;
    }

    private static HttpServer server(ExchangeHandler handler) throws IOException {
        HttpServer httpServer = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        httpServer.createContext(
                "/",
                exchange -> {
                    try {
                        handler.handle(exchange);
                    } finally {
                        exchange.close();
                    }
                });
        httpServer.start();
        return httpServer;
    }

    private static String body(HttpExchange exchange) throws IOException {
        return new String(exchange.getRequestBody().readAllBytes(), StandardCharsets.UTF_8);
    }

    private static void respond(HttpExchange exchange, int status, String json) throws IOException {
        byte[] body = json.getBytes(StandardCharsets.UTF_8);
        exchange.getResponseHeaders().add("Content-Type", "application/json");
        exchange.sendResponseHeaders(status, body.length);
        exchange.getResponseBody().write(body);
    }

    private static String[] sortedFieldNames(JsonNode node) {
        List<String> fields = new ArrayList<>();
        node.fieldNames().forEachRemaining(fields::add);
        fields.sort(String::compareTo);
        return fields.toArray(String[]::new);
    }

    @FunctionalInterface
    private interface ExchangeHandler {
        void handle(HttpExchange exchange) throws IOException;
    }
}
