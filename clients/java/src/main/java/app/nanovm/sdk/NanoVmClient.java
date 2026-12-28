package app.nanovm.sdk;

import com.fasterxml.jackson.core.JsonProcessingException;
import com.fasterxml.jackson.databind.DeserializationFeature;
import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import java.io.IOException;
import java.net.URI;
import java.net.URLEncoder;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Objects;
import java.util.Set;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.ExecutionException;
import java.util.function.Function;

/**
 * Java client for the NanoVM control-plane REST API.
 *
 * <p>The client is thread-safe. Every asynchronous operation is also cancellable through the
 * returned {@link CompletableFuture}.
 */
public final class NanoVmClient implements AutoCloseable {
    private static final byte[] EMPTY_BODY = new byte[0];
    private static final Set<String> RESERVED_ENDPOINT_HEADERS =
            Set.of("authorization", "host", "connection", "content-length");

    private final URI baseUri;
    private final String apiToken;
    private final Duration requestTimeout;
    private final HttpClient httpClient;
    private final ObjectMapper objectMapper;
    private final Set<CompletableFuture<?>> inFlight = ConcurrentHashMap.newKeySet();
    private volatile boolean closed;

    private NanoVmClient(Builder builder) {
        this.baseUri = normalizeBaseUri(builder.baseUri);
        this.apiToken = builder.apiToken;
        this.requestTimeout = Objects.requireNonNull(builder.requestTimeout, "requestTimeout");
        this.objectMapper =
                builder.objectMapper == null ? defaultObjectMapper() : builder.objectMapper;
        this.httpClient =
                builder.httpClient == null
                        ? HttpClient.newBuilder().connectTimeout(builder.connectTimeout).build()
                        : builder.httpClient;
    }

    public static Builder builder(URI baseUri) {
        return new Builder(baseUri);
    }

    public static Builder builder(String baseUri) {
        return builder(URI.create(baseUri));
    }

    public URI baseUri() {
        return baseUri;
    }

    public static ObjectMapper defaultObjectMapper() {
        return new ObjectMapper()
                .enable(DeserializationFeature.READ_UNKNOWN_ENUM_VALUES_USING_DEFAULT_VALUE)
                .disable(DeserializationFeature.FAIL_ON_UNKNOWN_PROPERTIES);
    }

    public VmHandle createVm(CreateVmRequest request) {
        return await(createVmAsync(request));
    }

    public CompletableFuture<VmHandle> createVmAsync(CreateVmRequest request) {
        return jsonAsync("POST", "/v1/vms", request, VmHandle.class);
    }

    public VmList listVms() {
        return await(listVmsAsync(null, null));
    }

    public VmList listVms(Integer limit, Long after) {
        return await(listVmsAsync(limit, after));
    }

    public CompletableFuture<VmList> listVmsAsync(Integer limit, Long after) {
        return jsonAsync("GET", listPath("/v1/vms", limit, after), null, VmList.class);
    }

    public VmStatus getVm(long vmId) {
        return await(getVmAsync(vmId));
    }

    public CompletableFuture<VmStatus> getVmAsync(long vmId) {
        return jsonAsync("GET", "/v1/vms/" + vmId, null, VmStatus.class);
    }

    public void startVm(long vmId) {
        await(startVmAsync(vmId));
    }

    public CompletableFuture<Void> startVmAsync(long vmId) {
        return emptyAsync("POST", "/v1/vms/" + vmId + "/start", null);
    }

    public void stopVm(long vmId) {
        await(stopVmAsync(vmId));
    }

    public CompletableFuture<Void> stopVmAsync(long vmId) {
        return emptyAsync("POST", "/v1/vms/" + vmId + "/stop", null);
    }

    public void destroyVm(long vmId) {
        await(destroyVmAsync(vmId));
    }

    public CompletableFuture<Void> destroyVmAsync(long vmId) {
        return emptyAsync("DELETE", "/v1/vms/" + vmId, null);
    }

    public Snapshot snapshotVm(long vmId) {
        return await(snapshotVmAsync(vmId, null));
    }

    public Snapshot snapshotVm(long vmId, String toDirectory) {
        return await(snapshotVmAsync(vmId, toDirectory));
    }

    public CompletableFuture<Snapshot> snapshotVmAsync(long vmId, String toDirectory) {
        Object request = toDirectory == null ? null : new SnapshotBody(toDirectory);
        return jsonAsync("POST", "/v1/vms/" + vmId + "/snapshot", request, Snapshot.class);
    }

    public SnapshotList listSnapshots() {
        return await(listSnapshotsAsync(null, null));
    }

    public SnapshotList listSnapshots(Integer limit, Long after) {
        return await(listSnapshotsAsync(limit, after));
    }

    public CompletableFuture<SnapshotList> listSnapshotsAsync(Integer limit, Long after) {
        return jsonAsync("GET", listPath("/v1/snapshots", limit, after), null, SnapshotList.class);
    }

    public VmHandle restoreSnapshot(long snapshotId) {
        return await(restoreSnapshotAsync(snapshotId));
    }

    public CompletableFuture<VmHandle> restoreSnapshotAsync(long snapshotId) {
        return jsonAsync("POST", "/v1/snapshots/" + snapshotId + "/restore", null, VmHandle.class);
    }

    public ForkResult forkSnapshot(long snapshotId) {
        return await(forkSnapshotAsync(snapshotId));
    }

    public CompletableFuture<ForkResult> forkSnapshotAsync(long snapshotId) {
        return jsonAsync("POST", "/v1/snapshots/" + snapshotId + "/fork", null, ForkResult.class);
    }

    public void deleteSnapshot(long snapshotId) {
        await(deleteSnapshotAsync(snapshotId));
    }

    public CompletableFuture<Void> deleteSnapshotAsync(long snapshotId) {
        return emptyAsync("DELETE", "/v1/snapshots/" + snapshotId, null);
    }

    public ExecResult exec(long vmId, ExecRequest request) {
        return await(execAsync(vmId, request));
    }

    public CompletableFuture<ExecResult> execAsync(long vmId, ExecRequest request) {
        return jsonAsync("POST", "/v1/vms/" + vmId + "/exec", request, ExecResult.class);
    }

    public byte[] readFile(long vmId, String path) {
        return await(readFileAsync(vmId, path));
    }

    public CompletableFuture<byte[]> readFileAsync(long vmId, String path) {
        String encoded =
                URLEncoder.encode(Objects.requireNonNull(path, "path"), StandardCharsets.UTF_8);
        return mapAsync(
                jsonAsync(
                        "GET",
                        "/v1/vms/" + vmId + "/files?path=" + encoded,
                        null,
                        FileReadBody.class),
                FileReadBody::content);
    }

    public long writeFile(long vmId, String path, byte[] content) {
        return await(writeFileAsync(vmId, path, content));
    }

    public CompletableFuture<Long> writeFileAsync(long vmId, String path, byte[] content) {
        FileWriteBody request =
                new FileWriteBody(Objects.requireNonNull(path, "path"), content, 0644);
        return mapAsync(
                jsonAsync("POST", "/v1/vms/" + vmId + "/files", request, FileWrittenBody.class),
                FileWrittenBody::bytes);
    }

    public long writeFile(long vmId, String path, byte[] content, int mode) {
        return await(writeFileAsync(vmId, path, content, mode));
    }

    public CompletableFuture<Long> writeFileAsync(
            long vmId, String path, byte[] content, int mode) {
        FileWriteBody request =
                new FileWriteBody(Objects.requireNonNull(path, "path"), content, mode);
        return mapAsync(
                jsonAsync("POST", "/v1/vms/" + vmId + "/files", request, FileWrittenBody.class),
                FileWrittenBody::bytes);
    }

    public Health health() {
        return await(healthAsync());
    }

    public CompletableFuture<Health> healthAsync() {
        return jsonAsync("GET", "/v1/health", null, Health.class);
    }

    public IssuedApiKey issueApiKey() {
        return await(issueApiKeyAsync());
    }

    public CompletableFuture<IssuedApiKey> issueApiKeyAsync() {
        return jsonAsync("POST", "/v1/keys", null, IssuedApiKey.class);
    }

    public ApiKeyList listApiKeys() {
        return await(listApiKeysAsync());
    }

    public CompletableFuture<ApiKeyList> listApiKeysAsync() {
        return jsonAsync("GET", "/v1/keys", null, ApiKeyList.class);
    }

    public void revokeApiKey(String keyId) {
        await(revokeApiKeyAsync(keyId));
    }

    public CompletableFuture<Void> revokeApiKeyAsync(String keyId) {
        String id = Objects.requireNonNull(keyId, "keyId");
        if (id.isBlank()) {
            throw new IllegalArgumentException("keyId must not be blank");
        }
        return emptyAsync(
                "DELETE", "/v1/keys/" + URLEncoder.encode(id, StandardCharsets.UTF_8), null);
    }

    public VmResource vm(VmHandle handle) {
        return vm(Objects.requireNonNull(handle, "handle").id());
    }

    public VmResource vm(long vmId) {
        return new VmResource(this, vmId);
    }

    public SnapshotResource snapshot(long snapshotId) {
        return new SnapshotResource(this, snapshotId);
    }

    /** A handle for making arbitrary HTTP requests to a forwarded guest endpoint. */
    public Endpoint endpoint(long vmId, int guestPort) {
        return new Endpoint(this, vmId, guestPort);
    }

    public HttpResponse<byte[]> endpointRequest(
            long vmId,
            int guestPort,
            String method,
            String pathAndQuery,
            byte[] body,
            Map<String, String> headers) {
        return await(endpointRequestAsync(vmId, guestPort, method, pathAndQuery, body, headers));
    }

    /**
     * Makes an endpoint request without rejecting non-2xx responses.
     *
     * <p>This is intended for protocol probes that need to inspect error status bodies. It still
     * throws for transport, timeout, and serialization failures.
     */
    public HttpResponse<byte[]> endpointRequestUnchecked(
            long vmId,
            int guestPort,
            String method,
            String pathAndQuery,
            byte[] body,
            Map<String, String> headers) {
        return await(
                endpointRequestUncheckedAsync(
                        vmId, guestPort, method, pathAndQuery, body, headers));
    }

    public CompletableFuture<HttpResponse<byte[]>> endpointRequestAsync(
            long vmId,
            int guestPort,
            String method,
            String pathAndQuery,
            byte[] body,
            Map<String, String> headers) {
        return endpointRequestInternalAsync(
                vmId, guestPort, method, pathAndQuery, body, headers, true);
    }

    public CompletableFuture<HttpResponse<byte[]>> endpointRequestUncheckedAsync(
            long vmId,
            int guestPort,
            String method,
            String pathAndQuery,
            byte[] body,
            Map<String, String> headers) {
        return endpointRequestInternalAsync(
                vmId, guestPort, method, pathAndQuery, body, headers, false);
    }

    private CompletableFuture<HttpResponse<byte[]>> endpointRequestInternalAsync(
            long vmId,
            int guestPort,
            String method,
            String pathAndQuery,
            byte[] body,
            Map<String, String> headers,
            boolean validateStatus) {
        String path = Endpoint.proxyPath(vmId, guestPort, pathAndQuery);
        byte[] payload = body == null ? EMPTY_BODY : body;
        HttpRequest.Builder builder =
                requestBuilder(path, method, payload, body != null, null, false);
        if (headers != null) {
            headers.forEach(
                    (name, value) -> {
                        if (RESERVED_ENDPOINT_HEADERS.contains(name.toLowerCase(Locale.ROOT))) {
                            throw new IllegalArgumentException("reserved endpoint header: " + name);
                        }
                        builder.header(name, value);
                    });
        }
        return validateStatus ? sendAsync(builder.build()) : sendUncheckedAsync(builder.build());
    }

    private <T> CompletableFuture<T> jsonAsync(
            String method, String path, Object request, Class<T> responseType) {
        try {
            byte[] body = request == null ? EMPTY_BODY : objectMapper.writeValueAsBytes(request);
            HttpRequest httpRequest =
                    requestBuilder(path, method, body, request != null, "application/json", true)
                            .build();
            return mapAsync(sendAsync(httpRequest), response -> decode(response, responseType));
        } catch (JsonProcessingException error) {
            return CompletableFuture.failedFuture(
                    new NanoVmException("cannot serialize request: " + error.getMessage(), error));
        }
    }

    private CompletableFuture<Void> emptyAsync(String method, String path, Object request) {
        return jsonAsync(method, path, request, Void.class);
    }

    private HttpRequest.Builder requestBuilder(
            String path,
            String method,
            byte[] body,
            boolean hasBody,
            String contentType,
            boolean addDefaultAccept) {
        ensureOpen();
        HttpRequest.Builder builder =
                HttpRequest.newBuilder(baseUri.resolve(path)).timeout(requestTimeout);
        if (addDefaultAccept) {
            builder.header("Accept", "application/json");
        }
        if (apiToken != null) {
            builder.header("Authorization", "Bearer " + apiToken);
        }
        if (hasBody) {
            if (contentType != null) {
                builder.header("Content-Type", contentType);
            }
            builder.method(method, HttpRequest.BodyPublishers.ofByteArray(body));
        } else {
            builder.method(method, HttpRequest.BodyPublishers.noBody());
        }
        return builder;
    }

    private CompletableFuture<HttpResponse<byte[]>> sendAsync(HttpRequest request) {
        return send(request, true);
    }

    private CompletableFuture<HttpResponse<byte[]>> sendUncheckedAsync(HttpRequest request) {
        return send(request, false);
    }

    private CompletableFuture<HttpResponse<byte[]>> send(HttpRequest request, boolean validate) {
        CompletableFuture<HttpResponse<byte[]>> transport =
                httpClient.sendAsync(request, HttpResponse.BodyHandlers.ofByteArray());
        CompletableFuture<HttpResponse<byte[]>> response = new CompletableFuture<>();
        transport.whenComplete(
                (value, error) -> {
                    if (error != null) {
                        response.completeExceptionally(normalizeAsyncError(error));
                    } else {
                        try {
                            response.complete(validate ? validateStatus(value) : value);
                        } catch (RuntimeException validationError) {
                            response.completeExceptionally(validationError);
                        }
                    }
                });
        response.whenComplete(
                (ignored, error) -> {
                    if (response.isCancelled()) {
                        transport.cancel(true);
                    }
                });
        return track(response);
    }

    private <T> T decode(HttpResponse<byte[]> response, Class<T> type) {
        if (type == Void.class || response.body().length == 0) {
            if (type == Void.class) {
                return null;
            }
            throw new NanoVmException("empty response for expected " + type.getSimpleName(), null);
        }
        try {
            return objectMapper.readValue(response.body(), type);
        } catch (IOException error) {
            throw new NanoVmException(
                    "cannot deserialize " + type.getSimpleName() + ": " + error.getMessage(),
                    error);
        }
    }

    private HttpResponse<byte[]> validateStatus(HttpResponse<byte[]> response) {
        if (response.statusCode() >= 200 && response.statusCode() < 300) {
            return response;
        }
        String code = "http_" + response.statusCode();
        String message = new String(response.body(), StandardCharsets.UTF_8);
        try {
            JsonNode error = objectMapper.readTree(response.body()).path("error");
            if (error.isObject()) {
                code = error.path("code").asText(code);
                message = error.path("message").asText(message);
            }
        } catch (IOException ignored) {
            // Non-JSON proxies are still surfaced using status and response text.
        }
        Duration retryAfter =
                response.headers()
                        .firstValue("retry-after")
                        .map(
                                value -> {
                                    try {
                                        return Duration.ofSeconds(Long.parseLong(value));
                                    } catch (NumberFormatException ignored) {
                                        return null;
                                    }
                                })
                        .orElse(null);
        throw new NanoVmException(response.statusCode(), code, message, retryAfter, null);
    }

    private <T> CompletableFuture<T> track(CompletableFuture<T> future) {
        inFlight.add(future);
        future.whenComplete((ignored, error) -> inFlight.remove(future));
        if (closed) {
            future.cancel(true);
        }
        return future;
    }

    private <I, O> CompletableFuture<O> mapAsync(
            CompletableFuture<I> source, Function<? super I, ? extends O> mapper) {
        CompletableFuture<O> mapped = new CompletableFuture<>();
        source.whenComplete(
                (value, error) -> {
                    if (error != null) {
                        mapped.completeExceptionally(unwrap(error));
                    } else {
                        try {
                            mapped.complete(mapper.apply(value));
                        } catch (RuntimeException mappingError) {
                            mapped.completeExceptionally(mappingError);
                        }
                    }
                });
        mapped.whenComplete(
                (ignored, error) -> {
                    if (mapped.isCancelled()) {
                        source.cancel(true);
                    }
                });
        return track(mapped);
    }

    private static Throwable normalizeAsyncError(Throwable error) {
        Throwable cause = unwrap(error);
        if (cause instanceof NanoVmException
                || cause instanceof java.util.concurrent.CancellationException) {
            return cause;
        }
        return new NanoVmException(cause.getMessage(), cause);
    }

    private static <T> T await(CompletableFuture<T> future) {
        try {
            return future.get();
        } catch (InterruptedException error) {
            future.cancel(true);
            Thread.currentThread().interrupt();
            throw new NanoVmException("request interrupted", error);
        } catch (ExecutionException error) {
            Throwable cause = unwrap(error.getCause());
            if (cause instanceof NanoVmException nanoVmException) {
                throw nanoVmException;
            }
            throw new NanoVmException(cause.getMessage(), cause);
        }
    }

    private static Throwable unwrap(Throwable error) {
        Throwable current = error;
        while ((current instanceof CompletionException || current instanceof ExecutionException)
                && current.getCause() != null) {
            current = current.getCause();
        }
        return current;
    }

    private static String listPath(String path, Integer limit, Long after) {
        StringBuilder result = new StringBuilder(path);
        char separator = '?';
        if (limit != null) {
            if (limit < 1 || limit > 1000) {
                throw new IllegalArgumentException("limit must be between 1 and 1000");
            }
            result.append(separator).append("limit=").append(limit);
            separator = '&';
        }
        if (after != null) {
            if (after < 0) {
                throw new IllegalArgumentException("after must not be negative");
            }
            result.append(separator).append("after=").append(after);
        }
        return result.toString();
    }

    private static URI normalizeBaseUri(URI baseUri) {
        Objects.requireNonNull(baseUri, "baseUri");
        if (baseUri.getScheme() == null || baseUri.getHost() == null) {
            throw new IllegalArgumentException("baseUri must be an absolute HTTP(S) URI");
        }
        if (!baseUri.getScheme().equals("http") && !baseUri.getScheme().equals("https")) {
            throw new IllegalArgumentException("baseUri must use http or https");
        }
        String value = baseUri.toString();
        return URI.create(
                value.endsWith("/") ? value.substring(0, value.length() - 1) + "/" : value + "/");
    }

    private void ensureOpen() {
        if (closed) {
            throw new IllegalStateException("NanoVmClient is closed");
        }
    }

    @Override
    public void close() {
        closed = true;
        inFlight.forEach(future -> future.cancel(true));
        inFlight.clear();
    }

    public static final class Builder {
        private final URI baseUri;
        private String apiToken;
        private Duration connectTimeout = Duration.ofSeconds(10);
        private Duration requestTimeout = Duration.ofSeconds(30);
        private HttpClient httpClient;
        private ObjectMapper objectMapper;

        private Builder(URI baseUri) {
            this.baseUri = Objects.requireNonNull(baseUri, "baseUri");
        }

        public Builder apiToken(String apiToken) {
            if (apiToken != null && apiToken.isBlank()) {
                throw new IllegalArgumentException("apiToken must not be blank");
            }
            this.apiToken = apiToken;
            return this;
        }

        public Builder apiTokenFromEnvironment() {
            return apiToken(System.getenv("NANOVM_API_TOKEN"));
        }

        public Builder connectTimeout(Duration connectTimeout) {
            this.connectTimeout = Objects.requireNonNull(connectTimeout, "connectTimeout");
            return this;
        }

        public Builder requestTimeout(Duration requestTimeout) {
            this.requestTimeout = Objects.requireNonNull(requestTimeout, "requestTimeout");
            return this;
        }

        public Builder httpClient(HttpClient httpClient) {
            this.httpClient = Objects.requireNonNull(httpClient, "httpClient");
            return this;
        }

        public Builder objectMapper(ObjectMapper objectMapper) {
            this.objectMapper = Objects.requireNonNull(objectMapper, "objectMapper");
            return this;
        }

        public NanoVmClient build() {
            return new NanoVmClient(this);
        }
    }

    public static final class Endpoint {
        private final NanoVmClient client;
        private final long vmId;
        private final int guestPort;

        private Endpoint(NanoVmClient client, long vmId, int guestPort) {
            this.client = client;
            this.vmId = vmId;
            this.guestPort = guestPort;
            if (guestPort < 1 || guestPort > 65535) {
                throw new IllegalArgumentException("guestPort must be between 1 and 65535");
            }
        }

        /** The root maps to the bare port route. A trailing slash misses the router. */
        private static String proxyPath(long vmId, int guestPort, String pathAndQuery) {
            String suffix = Objects.requireNonNull(pathAndQuery, "pathAndQuery");
            if (!suffix.startsWith("/")) {
                suffix = "/" + suffix;
            }
            if (suffix.equals("/") || suffix.startsWith("/?")) {
                suffix = suffix.substring(1);
            }
            return "/v1/vms/" + vmId + "/ports/" + guestPort + suffix;
        }

        public URI proxyUri(String pathAndQuery) {
            return client.baseUri.resolve(proxyPath(vmId, guestPort, pathAndQuery));
        }

        public HttpResponse<byte[]> request(
                String method, String pathAndQuery, byte[] body, Map<String, String> headers) {
            return client.endpointRequest(vmId, guestPort, method, pathAndQuery, body, headers);
        }

        public HttpResponse<byte[]> requestUnchecked(
                String method, String pathAndQuery, byte[] body, Map<String, String> headers) {
            return client.endpointRequestUnchecked(
                    vmId, guestPort, method, pathAndQuery, body, headers);
        }

        public CompletableFuture<HttpResponse<byte[]>> requestAsync(
                String method, String pathAndQuery, byte[] body, Map<String, String> headers) {
            return client.endpointRequestAsync(
                    vmId, guestPort, method, pathAndQuery, body, headers);
        }

        public CompletableFuture<HttpResponse<byte[]>> requestUncheckedAsync(
                String method, String pathAndQuery, byte[] body, Map<String, String> headers) {
            return client.endpointRequestUncheckedAsync(
                    vmId, guestPort, method, pathAndQuery, body, headers);
        }
    }

    private record SnapshotBody(String to_dir) {}

    private record FileReadBody(byte[] content) {}

    private record FileWriteBody(String path, List<Integer> content, int mode) {
        private FileWriteBody(String path, byte[] content, int mode) {
            this(path, unsigned(content), mode);
        }
    }

    private record FileWrittenBody(long bytes) {}

    private static List<Integer> unsigned(byte[] bytes) {
        List<Integer> content = new ArrayList<>(bytes.length);
        for (byte value : bytes) {
            content.add(Byte.toUnsignedInt(value));
        }
        return List.copyOf(content);
    }
}
