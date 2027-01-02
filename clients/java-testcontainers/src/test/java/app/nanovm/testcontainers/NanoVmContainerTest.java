package app.nanovm.testcontainers;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import app.nanovm.sdk.CreateVmRequest;
import app.nanovm.sdk.NanoVmClient;
import app.nanovm.sdk.PortForward;
import com.sun.net.httpserver.HttpExchange;
import com.sun.net.httpserver.HttpServer;
import java.io.IOException;
import java.net.InetSocketAddress;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.Base64;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.jupiter.api.Test;
import org.testcontainers.images.builder.Transferable;

final class NanoVmContainerTest {
    @Test
    void forksExistingSnapshotAndMapsContainerOperationsToSdk() throws Exception {
        try (FakeControlPlane controlPlane = new FakeControlPlane()) {
            NanoVmClient client =
                    NanoVmClient.builder(controlPlane.uri())
                            .apiToken("test-token")
                            .requestTimeout(Duration.ofSeconds(2))
                            .build();
            NanoVmContainer container =
                    NanoVmContainer.builder()
                            .client(client)
                            .snapshotId(7)
                            .withExposedPorts(8080)
                            .waitingFor(
                                    NanoVmWait.forHttp("/ready")
                                            .forPort(8080)
                                            .withStartupTimeout(Duration.ofSeconds(2)))
                            .withCopyToContainer(
                                    Transferable.of("before-ready"), "/tmp/before-ready.txt")
                            .build();

            container.start();
            container.start();

            assertTrue(container.isRunning());
            assertEquals("41", container.getContainerId());
            assertEquals(41, container.getVmId());
            assertEquals("127.0.0.1", container.getHost());
            assertEquals(31041, container.getMappedPort(8080));
            assertEquals(7, container.getSnapshotId());
            assertEquals(1, controlPlane.requests("POST /v1/snapshots/7/fork"));
            assertEquals(1, controlPlane.requests("POST /v1/vms/41/files"));

            NanoVmEndpoint endpoint = container.getEndpoint(8080);
            assertEquals(
                    controlPlane.uri().resolve("/v1/vms/41/ports/8080/health?full=true"),
                    endpoint.proxyUri("/health?full=true"));
            assertEquals(
                    controlPlane.uri().resolve("/v1/vms/41/ports/8080"), endpoint.proxyUri("/"));
            assertEquals(URI.create("http://127.0.0.1:31041/health"), endpoint.hostUri("/health"));
            assertEquals(200, endpoint.request("GET", "/ready", null, null).statusCode());
            assertEquals("hostname-41", container.execInContainer("/bin/hostname").stdout());
            assertEquals(0, container.execInContainer("/bin/hostname").exitCode());
            assertArrayEquals(
                    "guest-file".getBytes(StandardCharsets.UTF_8),
                    container.copyFileFromContainer("/tmp/read.txt"));

            container.copyFileToContainer(Transferable.of("copied", 0100600), "/tmp/copied.txt");
            assertEquals(2, controlPlane.requests("POST /v1/vms/41/files"));
            assertThrows(UnsupportedOperationException.class, container::getLogs);

            container.stop();
            container.stop();
            assertThrows(IllegalStateException.class, container::isRunning);
            assertEquals(1, controlPlane.requests("DELETE /v1/vms/41"));
            assertEquals(0, controlPlane.requests("DELETE /v1/snapshots/7"));
            container.close();
            assertEquals(0, controlPlane.requests("DELETE /v1/snapshots/7"));
        }
    }

    @Test
    void warmsSnapshotsAndCleansGeneratedResources() throws Exception {
        try (FakeControlPlane controlPlane = new FakeControlPlane()) {
            NanoVmContainer container =
                    NanoVmContainer.builder()
                            .controlPlaneUrl(controlPlane.uri().toString())
                            .apiToken("test-token")
                            .requestTimeout(Duration.ofSeconds(2))
                            .coldStartRequest(
                                    CreateVmRequest.builder()
                                            .template("catalogue")
                                            .portForwards(
                                                    List.of(
                                                            new PortForward(
                                                                    9090, "127.0.0.1", 32000)))
                                            .build())
                            .withExposedPorts(8080)
                            .waitingFor(
                                    NanoVmWait.forHttp("/ready")
                                            .forPort(8080)
                                            .withStartupTimeout(Duration.ofSeconds(2)))
                            .build();

            container.start();

            assertTrue(controlPlane.lastCreateBody().contains("\"template\":\"catalogue\""));
            assertEquals(8, container.getSnapshotId());
            assertEquals(77, container.getVmId());
            assertEquals(1, controlPlane.requests("POST /v1/vms"));
            assertEquals(1, controlPlane.requests("POST /v1/vms/12/start"));
            assertEquals(1, controlPlane.requests("POST /v1/vms/12/snapshot"));
            assertEquals(1, controlPlane.requests("DELETE /v1/vms/12"));
            assertEquals(1, controlPlane.requests("POST /v1/snapshots/8/fork"));
            assertTrue(controlPlane.lastCreateBody().contains("\"guest_port\":8080"));
            assertTrue(controlPlane.lastCreateBody().contains("\"host_port\":32000"));

            container.stop();

            assertEquals(1, controlPlane.requests("DELETE /v1/vms/77"));
            assertEquals(1, controlPlane.requests("DELETE /v1/snapshots/8"));
            container.start();
            assertEquals(2, controlPlane.requests("POST /v1/vms"));
            container.close();
        }
    }

    @Test
    void appliesResponsePredicateToNon2xxReadinessStatus() throws Exception {
        try (FakeControlPlane controlPlane = new FakeControlPlane()) {
            controlPlane.non2xxBody = "warming";
            NanoVmContainer container =
                    NanoVmContainer.builder()
                            .controlPlaneUrl(controlPlane.uri().toString())
                            .apiToken("test-token")
                            .snapshotId(7)
                            .withExposedPorts(8080)
                            .waitingFor(
                                    NanoVmWait.forHttp("/starting")
                                            .forPort(8080)
                                            .forStatusCode(503)
                                            .forResponsePredicate("warming"::equals)
                                            .withStartupTimeout(Duration.ofSeconds(2)))
                            .build();

            container.start();
            assertEquals(1, controlPlane.requests("GET /v1/vms/41/ports/8080/starting"));
            container.close();
        }
    }

    @Test
    void buildsBracketedIpv6HostUri() {
        NanoVmEndpoint endpoint =
                new NanoVmEndpoint(1, 8080, "::1", 31041, URI.create("http://localhost"), null);

        assertEquals(
                URI.create("http://[::1]:31041/health?full=true"),
                endpoint.hostUri("/health?full=true"));
        assertEquals(
                URI.create("http://localhost/v1/vms/1/ports/8080?q=1"), endpoint.proxyUri("/?q=1"));
    }

    @Test
    void boundsHttpReadinessByStartupTimeout() throws Exception {
        try (FakeControlPlane controlPlane = new FakeControlPlane()) {
            controlPlane.non2xxDelayMillis = 1_000;
            long startedAt = System.nanoTime();
            NanoVmContainer container =
                    NanoVmContainer.builder()
                            .controlPlaneUrl(controlPlane.uri().toString())
                            .apiToken("test-token")
                            .snapshotId(7)
                            .withExposedPorts(8080)
                            .waitingFor(
                                    NanoVmWait.forHttp("/starting")
                                            .forPort(8080)
                                            .forStatusCode(503)
                                            .withStartupTimeout(Duration.ofMillis(100)))
                            .build();

            assertThrows(IllegalStateException.class, container::start);
            long elapsedMillis = Duration.ofNanos(System.nanoTime() - startedAt).toMillis();
            assertTrue(elapsedMillis < 800, "readiness wait took " + elapsedMillis + " ms");
        }
    }

    @Test
    void rejectsWarmModeWithoutReadinessStrategy() {
        try (FakeControlPlane controlPlane = new FakeControlPlane()) {
            assertThrows(
                    IllegalArgumentException.class,
                    () ->
                            NanoVmContainer.builder()
                                    .controlPlaneUrl(controlPlane.uri().toString())
                                    .apiToken("test-token")
                                    .build());
        } catch (Exception error) {
            throw new AssertionError(error);
        }
    }

    @Test
    void restartRetriesFailedStopBeforeForkingAgain() throws Exception {
        try (FakeControlPlane server = new FakeControlPlane();
                NanoVmContainer container =
                        NanoVmContainer.builder()
                                .controlPlaneUrl(server.uri().toString())
                                .apiToken("test-token")
                                .snapshotId(7)
                                .build()) {
            container.start();
            server.rejectDelete = true;
            assertThrows(RuntimeException.class, container::stop);
            assertThrows(IllegalStateException.class, container::start);
            assertEquals(1, server.requests("POST /v1/snapshots/7/fork"));
            server.rejectDelete = false;
            container.start();
            assertEquals(3, server.requests("DELETE /v1/vms/41"));
            assertEquals(2, server.requests("POST /v1/snapshots/7/fork"));
            container.stop();
            assertEquals(0, server.requests("DELETE /v1/snapshots/7"));
        }
    }

    @Test
    void interruptedReadinessCompletesCleanupAndRestoresInterrupt() throws Exception {
        for (NanoVmWaitStrategy wait :
                List.of(
                        NanoVmWait.forHttp("/ready").forPort(8080),
                        NanoVmWait.forExec("/bin/true"))) {
            try (FakeControlPlane server = new FakeControlPlane();
                    NanoVmContainer container =
                            NanoVmContainer.builder()
                                    .controlPlaneUrl(server.uri().toString())
                                    .apiToken("test-token")
                                    .snapshotId(7)
                                    .withExposedPorts(8080)
                                    .waitingFor(wait)
                                    .build()) {
                server.blockProbe = true;
                AtomicBoolean interrupted = new AtomicBoolean();
                AtomicReference<RuntimeException> failure = new AtomicReference<>();
                Thread caller =
                        new Thread(
                                () -> {
                                    try {
                                        container.start();
                                    } catch (RuntimeException error) {
                                        failure.set(error);
                                        interrupted.set(Thread.currentThread().isInterrupted());
                                    }
                                });
                caller.start();
                try {
                    assertTrue(server.probeEntered.await(5, TimeUnit.SECONDS));
                    caller.interrupt();
                    caller.join(5000);
                    assertTrue(!caller.isAlive());
                    assertTrue(interrupted.get());
                    assertTrue(failure.get() instanceof IllegalStateException);
                    assertEquals(0, failure.get().getSuppressed().length);
                    assertEquals(1, server.requests("DELETE /v1/vms/41"));
                    assertEquals(0, server.requests("DELETE /v1/snapshots/7"));
                } finally {
                    server.releaseProbe.countDown();
                    caller.interrupt();
                    caller.join(5000);
                }
            }
        }
    }

    private static final class FakeControlPlane implements AutoCloseable {
        private final HttpServer server;
        private final ExecutorService executor = Executors.newCachedThreadPool();
        private final CountDownLatch probeEntered = new CountDownLatch(1);
        private final CountDownLatch releaseProbe = new CountDownLatch(1);
        private volatile boolean blockProbe;
        private volatile boolean rejectDelete;
        private final Map<String, AtomicInteger> requests = new ConcurrentHashMap<>();
        private volatile String lastCreateBody = "";
        private volatile String non2xxBody = "";
        private volatile long non2xxDelayMillis;

        private FakeControlPlane() throws IOException {
            server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
            server.setExecutor(executor);
            server.createContext("/", this::handle);
            server.start();
        }

        private URI uri() {
            return URI.create("http://127.0.0.1:" + server.getAddress().getPort());
        }

        private int requests(String request) {
            return requests.getOrDefault(request, new AtomicInteger()).get();
        }

        private String lastCreateBody() {
            return lastCreateBody;
        }

        private void handle(HttpExchange exchange) throws IOException {
            String method = exchange.getRequestMethod();
            String path = exchange.getRequestURI().getPath();
            String key = method + " " + path;
            requests.computeIfAbsent(key, ignored -> new AtomicInteger()).incrementAndGet();
            assertEquals(
                    "Bearer test-token", exchange.getRequestHeaders().getFirst("Authorization"));

            byte[] body = exchange.getRequestBody().readAllBytes();
            if (method.equals("POST") && path.equals("/v1/vms")) {
                lastCreateBody = new String(body, StandardCharsets.UTF_8);
            }
            if (blockProbe && (path.endsWith("/ready") || path.endsWith("/exec"))) {
                probeEntered.countDown();
                try {
                    releaseProbe.await(10, TimeUnit.SECONDS);
                } catch (InterruptedException error) {
                    Thread.currentThread().interrupt();
                }
            }
            if (method.equals("DELETE") && rejectDelete) {
                respond(exchange, 500, "{\"error\":{\"code\":\"internal\",\"message\":\"retry\"}}");
                return;
            }
            if (method.equals("DELETE")) {
                respond(exchange, 204, null);
                return;
            }
            if (method.equals("GET") && path.equals("/v1/health")) {
                respond(
                        exchange,
                        200,
                        "{\"ok\":true,\"backend\":\"mock\",\"version\":\"test\",\"uptime_secs\":1,\"started_at\":\"now\"}");
                return;
            }
            if (method.equals("POST") && path.equals("/v1/vms")) {
                respond(exchange, 201, vm(12, "created", 8080, 31012));
                return;
            }
            if (method.equals("POST") && path.equals("/v1/vms/12/start")) {
                respond(exchange, 204, null);
                return;
            }
            if (method.equals("POST") && path.equals("/v1/vms/12/snapshot")) {
                respond(
                        exchange,
                        200,
                        "{\"id\":8,\"display\":\"snapshot-8\",\"dir\":\"/tmp/snapshot-8\"}");
                return;
            }
            if (method.equals("POST") && path.equals("/v1/snapshots/7/fork")) {
                respond(
                        exchange,
                        200,
                        "{\"vm\":"
                                + vm(41, "running", 8080, 31041)
                                + ",\"fork_ms\":3,\"fork_count\":1,\"fork_total_ms\":3}");
                return;
            }
            if (method.equals("POST") && path.equals("/v1/snapshots/8/fork")) {
                respond(
                        exchange,
                        200,
                        "{\"vm\":"
                                + vm(77, "running", 8080, 31077)
                                + ",\"fork_ms\":2,\"fork_count\":2,\"fork_total_ms\":5}");
                return;
            }
            if (method.equals("GET") && path.equals("/v1/vms/41")) {
                respond(exchange, 200, "{\"id\":41,\"display\":\"vm-41\",\"state\":\"running\"}");
                return;
            }
            if (method.equals("POST") && path.matches("/v1/vms/\\d+/exec")) {
                respond(
                        exchange,
                        200,
                        "{\"exit_code\":0,\"stdout\":\"hostname-41\",\"stderr\":\"\",\"duration_ms\":1}");
                return;
            }
            if (method.equals("POST") && path.matches("/v1/vms/\\d+/files")) {
                respond(exchange, 200, "{\"bytes\":4}");
                return;
            }
            if (method.equals("GET") && path.matches("/v1/vms/\\d+/files")) {
                String encoded =
                        Base64.getEncoder()
                                .encodeToString("guest-file".getBytes(StandardCharsets.UTF_8));
                respond(exchange, 200, "{\"content\":\"" + encoded + "\"}");
                return;
            }
            if (method.equals("GET") && path.endsWith("/ports/8080/starting")) {
                if (non2xxDelayMillis > 0) {
                    try {
                        Thread.sleep(non2xxDelayMillis);
                    } catch (InterruptedException error) {
                        Thread.currentThread().interrupt();
                    }
                }
                respond(exchange, 503, non2xxBody);
                return;
            }
            if (method.equals("GET") && path.matches("/v1/vms/\\d+/ports/8080/.*")) {
                respond(exchange, 200, "ready");
                return;
            }
            respond(exchange, 404, "{\"error\":{\"code\":\"not_found\",\"message\":\"missing\"}}");
        }

        private static String vm(long id, String state, int guestPort, int hostPort) {
            return "{\"id\":"
                    + id
                    + ",\"display\":\"vm-"
                    + id
                    + "\",\"state\":\""
                    + state
                    + "\",\"endpoints\":[{\"guest_port\":"
                    + guestPort
                    + ",\"host_address\":\"127.0.0.1\",\"host_port\":"
                    + hostPort
                    + "}]}";
        }

        private static void respond(HttpExchange exchange, int status, String body)
                throws IOException {
            byte[] content = body == null ? new byte[0] : body.getBytes(StandardCharsets.UTF_8);
            if (content.length > 0) {
                exchange.getResponseHeaders().add("Content-Type", "application/json");
            }
            exchange.sendResponseHeaders(status, content.length);
            if (content.length > 0) {
                exchange.getResponseBody().write(content);
            }
            exchange.close();
        }

        @Override
        public void close() {
            server.stop(0);
            executor.shutdownNow();
        }
    }
}
